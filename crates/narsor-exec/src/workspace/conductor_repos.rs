//! Repository work for the conductor in chat mode (R20-R24).
//!
//! The conductor edits and commits inside its own clone. Its own git has
//! the task's git access to a repository with a `git_credential` (see
//! [`super::task_git`]), like every agent of the task. The runner does
//! three things with its own git access, and this module holds them:
//!
//! * [`RepositoryOps::clone_repository`]: a clone of a workspace repository
//!   into the conductor's directory.
//! * [`RepositoryOps::push_new_branch`]: a push of the clone's `HEAD` as a
//!   NEW branch of the workspace's remote.
//! * [`RepositoryOps::open_change_request`]: a merge request (GitLab) or
//!   pull request (GitHub) for a pushed branch, through [`ChangeRequestApi`].
//!
//! # Why the push goes through a mirror
//!
//! The clone is the conductor's: it may hold any `.git/config` and any hook
//! (`url.*.insteadOf`, `credential.helper`, `core.sshCommand`, `pre-push`).
//! A `git push` run in it would run those with the runner's credentials. So
//! the runner never runs a push, or any command that reads configuration,
//! in the clone. It fetches the clone's `HEAD` into a bare repository that
//! only narsor writes (a fresh `push-mirrors/<repo>-<id>.git` for every push, deleted after it, created with no template
//! and used with `core.hooksPath=/dev/null`) and pushes from there to the
//! URL the workspace definition gives. The one command that touches the
//! clone is that fetch. It runs in the mirror and reads the clone's
//! repository only as a source of objects: `git-upload-pack` reads only the
//! protected configuration for its helper commands, and runs no hook.
//!
//! The push targets `refs/heads/<branch>` with a lease that expects the ref
//! to be absent (`--force-with-lease=refs/heads/<branch>:`). The remote
//! decides atomically, so a branch that appears between the check and the
//! push is not overwritten, and a fast-forward of an existing branch is
//! refused too.
//!
//! # Every git subprocess
//!
//! * `GIT_TERMINAL_PROMPT=0`, no standard input;
//! * `GIT_ALLOW_PROTOCOL=https` (local transports only through the explicit
//!   test seam [`RemoteSchemes::HttpsAndLocal`], never in production; the
//!   fetch from the clone allows `file` and nothing else);
//! * `http.followRedirects=false`;
//! * `core.hooksPath=/dev/null` and the repository variables of the
//!   environment (`GIT_DIR` and others) removed;
//! * the working directory is a narsor-owned directory, not one the
//!   conductor can write, so no repository of the conductor's is found;
//! * the user's git setup only as far as the runner's [`GitAccess`] allows;
//! * its own process group, killed when the call ends or is cancelled, and
//!   a time limit (see [`DEFAULT_GIT_TIMEOUT`]).
//!
//! # What this module cannot enforce
//!
//! A workspace remote that embeds a user name or password is refused, not
//! cleaned. A remote that is not `https://` is refused too: an `ssh` remote
//! would need the user's keys, which this module does not hand out. Under
//! [`GitAccess::User`] the user's own `~/.gitconfig` (their credential
//! helpers, and their `url.*.insteadOf` rewrites) still applies, as it did
//! to the clone of the workspace; the rewrites cannot leave `https` because
//! of the protocol allow-list.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};

use super::provisioner::{git_command, redact_credentials, GitAccess};
use crate::engine::actions::process_group::GroupGuard;
use narsor_protocol::display::without_unsafe_chars;

/// How long one git subprocess may run. Generous on purpose: a clone of a
/// large repository over a slow link may need many minutes.
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// The environment variable that carries a declared token to the one-shot
/// credential helper of a git subprocess. The token is never an argument.
const TOKEN_ENV: &str = "NARSOR_REPO_TOKEN";

/// The ref the clone's `HEAD` is fetched to in the mirror.
const STAGED_REF: &str = "refs/narsor/staged";

/// A credential helper that answers `get` with the token only when git asks
/// for `host` (as in the credential protocol: `host[:port]`). `None` for a
/// host that has characters a shell word would need quoting for.
fn one_shot_helper(host: &str) -> Option<String> {
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return None;
    }
    Some(format!(
        "!f() {{ test \"$1\" = get || exit 0; asked=; \
         while IFS= read -r line; do case \"$line\" in host=*) asked=\"${{line#host=}}\";; esac; done; \
         test \"$asked\" = '{host}' || exit 0; \
         printf 'username=x-access-token\\n'; \
         printf 'password=%s\\n' \"${TOKEN_ENV}\"; }}; f"
    ))
}

/// Variables that would point git at another repository than the one a
/// command names.
const REPOSITORY_ENVS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
];

/// The longest piece of git's own text shown to the conductor.
const MESSAGE_LIMIT: usize = 400;

/// The longest title and description of a merge request.
const TITLE_LIMIT: usize = 250;
const DESCRIPTION_LIMIT: usize = 60_000;

// ---------------------------------------------------------------------------
// Settings and inputs
// ---------------------------------------------------------------------------

/// Which remotes the runner talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteSchemes {
    /// `https://` only. The production setting.
    HttpsOnly,
    /// `https://`, and absolute local paths or `file://`. A seam for tests
    /// that use bare repositories as remotes. Production code never builds
    /// it.
    HttpsAndLocal,
}

/// The tokens the task declared as secrets, for the forges.
///
/// `Debug` shows no value.
#[derive(Clone, Default)]
pub struct RepositoryTokens {
    github: Option<String>,
    gitlab: Option<String>,
    /// Enterprise hosts the task declared (`GH_HOST`, `GITLAB_HOST`), in
    /// lower case. A token goes only to `github.com`, `gitlab.com` and these.
    github_host: Option<String>,
    gitlab_host: Option<String>,
}

impl RepositoryTokens {
    /// No token at all.
    pub fn none() -> Self {
        Self::default()
    }

    /// From the declared secrets: `GH_TOKEN` and `GITLAB_TOKEN`, and the
    /// enterprise hosts `GH_HOST` and `GITLAB_HOST` (a host name, with a port
    /// when the remote has one). An empty value counts as none.
    pub fn from_declared<'a>(secrets: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut tokens = Self::default();
        for (name, value) in secrets {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match name {
                "GH_TOKEN" => tokens.github = Some(value.to_string()),
                "GITLAB_TOKEN" => tokens.gitlab = Some(value.to_string()),
                "GH_HOST" => tokens.github_host = Some(value.to_ascii_lowercase()),
                "GITLAB_HOST" => tokens.gitlab_host = Some(value.to_ascii_lowercase()),
                _ => {}
            }
        }
        tokens
    }

    /// The provider, host and project of a remote, from its text. Only the
    /// exact hosts `github.com` and `gitlab.com`, and the declared
    /// enterprise hosts, count; any other host is not a forge here.
    pub fn detect_provider(&self, remote_url: &str) -> Option<(Provider, String, String)> {
        let url = reqwest::Url::parse(remote_url).ok()?;
        if url.scheme() != "https" {
            return None;
        }
        let bare = url.host_str()?.to_ascii_lowercase();
        let host = match url.port() {
            Some(port) => format!("{bare}:{port}"),
            None => bare.clone(),
        };
        let declared = |declared: &Option<String>| {
            declared
                .as_deref()
                .is_some_and(|name| name == bare || name == host)
        };
        let provider = if bare == "github.com" || declared(&self.github_host) {
            Provider::GitHub
        } else if bare == "gitlab.com" || declared(&self.gitlab_host) {
            Provider::GitLab
        } else {
            return None;
        };
        let project = url
            .path()
            .trim_matches('/')
            .trim_end_matches(".git")
            .trim_end_matches('/')
            .to_string();
        if project.is_empty() {
            return None;
        }
        Some((provider, host, project))
    }

    fn for_provider(&self, provider: Provider) -> Option<&str> {
        match provider {
            Provider::GitHub => self.github.as_deref(),
            Provider::GitLab => self.gitlab.as_deref(),
        }
    }
}

impl fmt::Debug for RepositoryTokens {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RepositoryTokens")
            .field("github", &self.github.as_ref().map(|_| "********"))
            .field("gitlab", &self.gitlab.as_ref().map(|_| "********"))
            .finish()
    }
}

/// One repository of the task's workspace, as the conductor's operations
/// see it.
#[derive(Debug, Clone)]
pub struct RepoSite {
    /// The name of the repository in the workspace.
    pub name: String,
    /// The remote URL the workspace definition gives.
    pub remote_url: String,
    /// The agents' clone. It is only read, as a source of objects.
    pub workspace_dir: PathBuf,
    /// The branches the task works on or from. A push never goes to them.
    pub task_branches: Vec<String>,
}

/// The directories the operations use.
#[derive(Debug, Clone)]
pub struct RepoDirs {
    /// The conductor's own directory, where the clones go.
    pub clones: PathBuf,
    /// The narsor-owned directory of the push mirrors.
    pub mirrors: PathBuf,
}

// ---------------------------------------------------------------------------
// Outcomes
// ---------------------------------------------------------------------------

/// What became of a clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloneOutcome {
    /// The clone is made.
    Cloned {
        /// The directory name below the clones directory.
        directory: String,
        /// The full path.
        path: PathBuf,
        /// The branch the clone is on, when it is on one.
        branch: Option<String>,
    },
    /// Nothing was done; the text says why.
    Refused(String),
    /// The remote wants credentials the runner has not got.
    NoCredentials,
    /// git failed.
    Failed(String),
}

impl CloneOutcome {
    /// A sentence for the conductor.
    pub fn message(&self) -> String {
        match self {
            Self::Cloned {
                directory,
                path,
                branch,
            } => format!(
                "cloned into '{directory}' ({}), on {}. Edit and commit there; the runner pushes.",
                path.display(),
                branch
                    .as_deref()
                    .map_or("a detached commit".to_string(), |branch| format!(
                        "branch '{branch}'"
                    ))
            ),
            Self::Refused(reason) => format!("not cloned: {reason}"),
            Self::NoCredentials => "not cloned (no credentials for the remote)".to_string(),
            Self::Failed(detail) => format!("not cloned: {detail}"),
        }
    }
}

/// What became of a push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    /// The new branch exists on the remote.
    Pushed {
        /// The branch.
        branch: String,
        /// The commit it points to.
        commit: String,
    },
    /// The branch exists on the remote already. Nothing was changed there.
    BranchExists,
    /// No credentials: nothing was pushed, and the commit is in the clone.
    NoCredentials,
    /// Nothing was done; the text says why.
    Refused(String),
    /// git failed.
    Failed(String),
}

impl PushOutcome {
    /// A sentence for the conductor.
    pub fn message(&self) -> String {
        match self {
            Self::Pushed { branch, commit } => {
                format!("pushed new branch '{branch}' at {commit}")
            }
            Self::BranchExists => {
                "refused, branch exists: the remote has this branch already, and only new branches are pushed. Pick another name.".to_string()
            }
            Self::NoCredentials => {
                "not pushed (no credentials); the commit stays in your clone".to_string()
            }
            Self::Refused(reason) => format!("not pushed: {reason}"),
            Self::Failed(detail) => format!("not pushed: {detail}; the commit stays in your clone"),
        }
    }
}

/// What became of a merge request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeRequestOutcome {
    /// It is open.
    Opened {
        /// The address, when the forge returned one.
        url: Option<String>,
    },
    /// Nothing was opened; the text says why.
    NotOpened(String),
}

impl ChangeRequestOutcome {
    /// A sentence for the conductor.
    pub fn message(&self) -> String {
        match self {
            Self::Opened { url: Some(url) } => format!("opened: {url}"),
            Self::Opened { url: None } => "opened".to_string(),
            Self::NotOpened(reason) => format!("not opened: {reason}"),
        }
    }
}

// ---------------------------------------------------------------------------
// The forge API seam
// ---------------------------------------------------------------------------

/// The forge a remote belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// GitHub (pull requests).
    GitHub,
    /// GitLab (merge requests).
    GitLab,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
        }
    }

    fn token_name(self) -> &'static str {
        match self {
            Self::GitHub => "GH_TOKEN",
            Self::GitLab => "GITLAB_TOKEN",
        }
    }
}

/// A merge or pull request to open.
#[derive(Clone, PartialEq, Eq)]
pub struct ChangeRequest {
    /// The forge.
    pub provider: Provider,
    /// The forge's host, with a port when the remote has one.
    pub host: String,
    /// The project: `owner/name` (GitHub), or the path with groups (GitLab).
    pub project: String,
    /// The pushed branch.
    pub source_branch: String,
    /// The default branch of the remote.
    pub target_branch: String,
    /// The title.
    pub title: String,
    /// The text.
    pub description: String,
    /// The declared token.
    pub token: String,
}

impl fmt::Debug for ChangeRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChangeRequest")
            .field("provider", &self.provider)
            .field("host", &self.host)
            .field("project", &self.project)
            .field("source_branch", &self.source_branch)
            .field("target_branch", &self.target_branch)
            .field("title", &self.title)
            .field("token", &"********")
            .finish_non_exhaustive()
    }
}

/// The address a forge returned for an opened request.
pub type ChangeRequestResult = Result<Option<String>, String>;

/// A boxed future of [`ChangeRequestResult`].
pub type ChangeRequestFuture = Pin<Box<dyn Future<Output = ChangeRequestResult> + Send>>;

/// The one call to a forge. The real client is [`RestChangeRequests`]; the
/// tests give a fake.
pub trait ChangeRequestApi: Send + Sync {
    /// Opens `request`. `Err` holds a sentence for the conductor, with no
    /// secret in it.
    fn open(&self, request: ChangeRequest) -> ChangeRequestFuture;
}

/// The address and the JSON body of the REST call that opens `request`.
pub fn rest_call(request: &ChangeRequest) -> Result<(reqwest::Url, Value), String> {
    match request.provider {
        Provider::GitHub => {
            if request.project.split('/').count() != 2 {
                return Err(format!(
                    "'{}' is not an owner/name project of GitHub",
                    request.project
                ));
            }
            let base = if request.host == "github.com" {
                "https://api.github.com".to_string()
            } else {
                format!("https://{}/api/v3", request.host)
            };
            let url = reqwest::Url::parse(&format!("{base}/repos/{}/pulls", request.project))
                .map_err(|error| error.to_string())?;
            Ok((
                url,
                json!({
                    "title": request.title,
                    "head": request.source_branch,
                    "base": request.target_branch,
                    "body": request.description,
                }),
            ))
        }
        Provider::GitLab => {
            let project = request.project.replace('/', "%2F");
            let url = reqwest::Url::parse(&format!(
                "https://{}/api/v4/projects/{project}/merge_requests",
                request.host
            ))
            .map_err(|error| error.to_string())?;
            Ok((
                url,
                json!({
                    "source_branch": request.source_branch,
                    "target_branch": request.target_branch,
                    "title": request.title,
                    "description": request.description,
                }),
            ))
        }
    }
}

/// The forge client: the REST API of GitHub and GitLab over `reqwest`
/// (rustls). It follows no redirect, so a token never goes to another host
/// than the remote's. `gh` and `glab` are not used: a pod may not have them.
///
/// Its address and body construction ([`rest_call`]) are tested; the call
/// itself needs a forge, and was not run against one.
#[derive(Debug, Clone, Default)]
pub struct RestChangeRequests;

impl ChangeRequestApi for RestChangeRequests {
    fn open(&self, request: ChangeRequest) -> ChangeRequestFuture {
        Box::pin(async move {
            let (url, body) = rest_call(&request)?;
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(60))
                .user_agent("narsor")
                .build()
                .map_err(|_| "the HTTP client cannot be built".to_string())?;
            let call = client.post(url).json(&body);
            let call = match request.provider {
                Provider::GitHub => call
                    .bearer_auth(&request.token)
                    .header("Accept", "application/vnd.github+json"),
                Provider::GitLab => call.header("PRIVATE-TOKEN", &request.token),
            };
            let response = call
                .send()
                .await
                .map_err(|_| format!("{} cannot be reached", request.provider.name()))?;
            let status = response.status();
            let reply: Value = response.json().await.unwrap_or(Value::Null);
            if status.is_success() {
                let key = match request.provider {
                    Provider::GitHub => "html_url",
                    Provider::GitLab => "web_url",
                };
                let url = reply
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|url| url.starts_with("https://"))
                    .map(printable);
                return Ok(url);
            }
            let reason = match status.as_u16() {
                401 | 403 => "the token was refused (wrong or too narrow)".to_string(),
                404 => "the project was not found for this token".to_string(),
                code => {
                    let detail = reply
                        .get("message")
                        .and_then(Value::as_str)
                        .map(|text| format!(": {}", shorten(text)))
                        .unwrap_or_default();
                    format!("{} answered {code}{detail}", request.provider.name())
                }
            };
            Err(reason)
        })
    }
}

// ---------------------------------------------------------------------------
// The operations
// ---------------------------------------------------------------------------

/// The runner's repository operations for the conductor.
///
/// One value serves a whole task; operations run one at a time (they
/// share the mirrors and the clones directory).
pub struct RepositoryOps {
    access: GitAccess,
    schemes: RemoteSchemes,
    timeout: Duration,
    tokens: RepositoryTokens,
    gate: tokio::sync::Mutex<()>,
}

impl fmt::Debug for RepositoryOps {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RepositoryOps")
            .field("access", &self.access)
            .field("schemes", &self.schemes)
            .field("timeout", &self.timeout)
            .field("tokens", &self.tokens)
            .finish()
    }
}

impl RepositoryOps {
    /// The production setting: `https://` remotes only, the default time
    /// limit.
    pub fn new(access: GitAccess, tokens: RepositoryTokens) -> Self {
        Self {
            access,
            schemes: RemoteSchemes::HttpsOnly,
            timeout: DEFAULT_GIT_TIMEOUT,
            tokens,
            gate: tokio::sync::Mutex::new(()),
        }
    }

    /// Another time limit for one git subprocess.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How long a whole operation may run: it makes up to three git calls
    /// one after the other, each with its own limit, so this is longer than
    /// one limit but not three times as long.
    pub fn deadline(&self) -> Duration {
        self.timeout + self.timeout / 2
    }

    /// TEST SEAM. Also accepts absolute local paths and `file://` remotes,
    /// so a test can use bare repositories as remotes. Production code
    /// must not call it.
    pub fn with_local_remotes_for_tests(mut self) -> Self {
        self.schemes = RemoteSchemes::HttpsAndLocal;
        self
    }

    // ----- clone -----------------------------------------------------------

    /// Clones the remote of `site` into `dirs.clones/<directory or the
    /// repository's name>`, on `base_branch`, or on the remote's default
    /// branch. `--reference` the agents' clone and `--dissociate`, so the
    /// clone shares nothing with it afterwards. An existing target is
    /// refused.
    pub async fn clone_repository(
        &self,
        site: &RepoSite,
        dirs: &RepoDirs,
        base_branch: Option<&str>,
        directory: Option<&str>,
    ) -> CloneOutcome {
        let _turn = self.gate.lock().await;
        if let Err(reason) = self.check_remote(&site.remote_url) {
            return CloneOutcome::Refused(reason);
        }
        let name = directory.unwrap_or(&site.name);
        if let Err(reason) = check_directory_name(name) {
            return CloneOutcome::Refused(format!("the clone name '{}' {reason}", shown(name)));
        }
        if let Some(branch) = base_branch {
            if let Err(reason) = check_branch_name(branch) {
                return CloneOutcome::Refused(format!(
                    "the base branch '{}' {reason}",
                    shown(branch)
                ));
            }
        }
        if let Err(error) = std::fs::create_dir_all(&dirs.clones)
            .and_then(|()| std::fs::create_dir_all(&dirs.mirrors))
        {
            return CloneOutcome::Failed(format!("a directory cannot be made: {}", error.kind()));
        }
        let target = dirs.clones.join(name);
        if std::fs::symlink_metadata(&target).is_ok() {
            return CloneOutcome::Refused(format!(
                "'{name}' exists already. Use that clone, or call repo_clone again with another name."
            ));
        }

        let mut args = self.hardening(site.remote_url.as_str());
        args.extend([
            "clone".to_string(),
            "--quiet".to_string(),
            "--template=".to_string(),
        ]);
        if site.workspace_dir.join(".git").is_dir() {
            args.extend([
                "--reference".to_string(),
                site.workspace_dir.display().to_string(),
                "--dissociate".to_string(),
            ]);
        }
        if let Some(branch) = base_branch {
            args.extend(["--branch".to_string(), branch.to_string()]);
        }
        args.extend([
            "--".to_string(),
            site.remote_url.clone(),
            target.display().to_string(),
        ]);
        let token = self.token_for(&site.remote_url);
        let run = self
            .git(&dirs.mirrors, self.network_protocols(), token, args)
            .await;
        let failure = match run {
            Ok(run) if run.ok => None,
            Ok(run) => Some(classify(&run.stderr, token)),
            Err(error) => Some(Failure::Other(error)),
        };
        if let Some(failure) = failure {
            // A half-made target is the runner's own: it did not exist.
            let _ = std::fs::remove_dir_all(&target);
            return match failure {
                Failure::NoCredentials => CloneOutcome::NoCredentials,
                Failure::BranchExists | Failure::Other(_) if base_branch.is_some() => {
                    CloneOutcome::Failed(format!(
                        "the clone failed; does branch '{}' exist on the remote? ({})",
                        shown(base_branch.unwrap_or_default()),
                        failure.detail()
                    ))
                }
                other => CloneOutcome::Failed(other.detail()),
            };
        }
        if let Some(token) = token {
            let config = std::fs::read_to_string(target.join(".git/config")).unwrap_or_default();
            if config.contains(token) {
                let _ = std::fs::remove_dir_all(&target);
                return CloneOutcome::Failed(
                    "the clone's configuration holds a credential; it was removed".to_string(),
                );
            }
        }
        CloneOutcome::Cloned {
            directory: name.to_string(),
            branch: head_branch(&target),
            path: target,
        }
    }

    // ----- push ------------------------------------------------------------

    /// Pushes the `HEAD` of the clone at `clone_dir` as the new branch
    /// `branch` of the remote of `site`. See the module text for how.
    pub async fn push_new_branch(
        &self,
        site: &RepoSite,
        dirs: &RepoDirs,
        clone_dir: &Path,
        branch: &str,
    ) -> PushOutcome {
        let _turn = self.gate.lock().await;
        if let Err(reason) = check_branch_name(branch) {
            return PushOutcome::Refused(format!("the branch name '{}' {reason}", shown(branch)));
        }
        if let Err(reason) = self.check_remote(&site.remote_url) {
            return PushOutcome::Refused(reason);
        }
        if let Err(reason) = check_clone_dir(clone_dir) {
            return PushOutcome::Refused(reason);
        }
        if let Err(error) = std::fs::create_dir_all(&dirs.mirrors) {
            return PushOutcome::Failed(format!("a directory cannot be made: {}", error.kind()));
        }
        let remote = match self.inspect_remote(site, dirs, Some(branch)).await {
            Ok(remote) => remote,
            Err(Failure::NoCredentials) => return PushOutcome::NoCredentials,
            Err(failure) => return PushOutcome::Failed(failure.detail()),
        };
        if let Some(refusal) = refuse_protected(branch, &remote, site) {
            return PushOutcome::Refused(refusal);
        }
        if remote.branch_exists {
            return PushOutcome::BranchExists;
        }

        let mirror_guard = match self.prepare_mirror(site, dirs).await {
            Ok(guard) => guard,
            Err(error) => return PushOutcome::Failed(error),
        };
        let mirror = mirror_guard.0.clone();
        if let Err(reason) = check_clone_internals(clone_dir) {
            return PushOutcome::Refused(reason);
        }
        // The only command that reads the conductor's repository: it asks
        // `git-upload-pack` for the objects of `HEAD`, from the mirror.
        let mut fetch = self.hardening("");
        fetch.extend([
            format!("--git-dir={}", mirror.display()),
            "fetch".to_string(),
            "--quiet".to_string(),
            "--no-tags".to_string(),
            "--no-write-fetch-head".to_string(),
            "--no-recurse-submodules".to_string(),
            "--".to_string(),
            clone_dir.join(".git").display().to_string(),
            format!("+HEAD:{STAGED_REF}"),
        ]);
        match self.git(&dirs.mirrors, "file", None, fetch).await {
            Ok(run) if run.ok => {}
            Ok(run) => {
                return PushOutcome::Refused(format!(
                    "the clone has no commit to push ({})",
                    shorten(&run.stderr)
                ))
            }
            Err(error) => return PushOutcome::Failed(error),
        }
        let commit = match self
            .git(
                &dirs.mirrors,
                "file",
                None,
                vec![
                    format!("--git-dir={}", mirror.display()),
                    "rev-parse".to_string(),
                    "--verify".to_string(),
                    format!("{STAGED_REF}^{{commit}}"),
                ],
            )
            .await
        {
            Ok(run) if run.ok => run.stdout,
            _ => return PushOutcome::Failed("the staged commit cannot be read".to_string()),
        };

        let token = self.token_for(&site.remote_url);
        let mut push = self.hardening(site.remote_url.as_str());
        push.extend([
            format!("--git-dir={}", mirror.display()),
            "push".to_string(),
            "--porcelain".to_string(),
            "--no-follow-tags".to_string(),
            "--no-recurse-submodules".to_string(),
            // The ref must not exist: the remote decides, atomically.
            format!("--force-with-lease=refs/heads/{branch}:"),
            "--".to_string(),
            site.remote_url.clone(),
            format!("{STAGED_REF}:refs/heads/{branch}"),
        ]);
        match self
            .git(&dirs.mirrors, self.network_protocols(), token, push)
            .await
        {
            Ok(run) if run.ok => PushOutcome::Pushed {
                branch: branch.to_string(),
                commit,
            },
            Ok(run) => match classify(&format!("{}\n{}", run.stdout, run.stderr), token) {
                Failure::NoCredentials => PushOutcome::NoCredentials,
                Failure::BranchExists => PushOutcome::BranchExists,
                Failure::Other(detail) => PushOutcome::Failed(detail),
            },
            Err(error) => PushOutcome::Failed(error),
        }
    }

    // ----- merge request ---------------------------------------------------

    /// Opens a merge or pull request from the pushed `branch` to the remote's
    /// default branch, through `api`, with the declared token.
    ///
    /// `default_branch` is the target when the caller knows it; `None` asks
    /// the remote.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_change_request(
        &self,
        site: &RepoSite,
        dirs: &RepoDirs,
        api: &dyn ChangeRequestApi,
        branch: &str,
        title: &str,
        description: &str,
        default_branch: Option<&str>,
    ) -> ChangeRequestOutcome {
        let _turn = self.gate.lock().await;
        if let Err(reason) = check_branch_name(branch) {
            return ChangeRequestOutcome::NotOpened(format!(
                "the branch name '{}' {reason}",
                shown(branch)
            ));
        }
        let title = title.trim();
        if title.is_empty()
            || title.chars().count() > TITLE_LIMIT
            || title.chars().any(char::is_control)
        {
            return ChangeRequestOutcome::NotOpened(
                "the title must be one line of at most 250 characters".to_string(),
            );
        }
        if description.len() > DESCRIPTION_LIMIT {
            return ChangeRequestOutcome::NotOpened("the description is too long".to_string());
        }
        let Some((provider, host, project)) = self.tokens.detect_provider(&site.remote_url) else {
            return ChangeRequestOutcome::NotOpened(
                "the remote is not on a forge the runner knows (GitHub or GitLab)".to_string(),
            );
        };
        let Some(token) = self.tokens.for_provider(provider) else {
            return ChangeRequestOutcome::NotOpened(format!(
                "the task has no {} secret, so no {} request can be opened. The branch stays pushed; the operator can open it.",
                provider.token_name(),
                provider.name()
            ));
        };
        let target = match default_branch {
            Some(target) => target.to_string(),
            None => match self.inspect_remote(site, dirs, Some(branch)).await {
                Ok(RemoteView {
                    default_branch: Some(target),
                    branch_exists,
                }) => {
                    if !branch_exists {
                        return ChangeRequestOutcome::NotOpened(format!(
                            "branch '{}' is not on the remote; push it first",
                            shown(branch)
                        ));
                    }
                    target
                }
                Ok(_) => {
                    return ChangeRequestOutcome::NotOpened(
                        "the default branch of the remote is not known".to_string(),
                    )
                }
                Err(Failure::NoCredentials) => {
                    return ChangeRequestOutcome::NotOpened(
                        "the remote cannot be read without credentials".to_string(),
                    )
                }
                Err(failure) => return ChangeRequestOutcome::NotOpened(failure.detail()),
            },
        };
        if target == branch {
            return ChangeRequestOutcome::NotOpened(
                "the branch is the default branch; a request needs another one".to_string(),
            );
        }
        let request = ChangeRequest {
            provider,
            host,
            project,
            source_branch: branch.to_string(),
            target_branch: target,
            title: title.to_string(),
            description: description.to_string(),
            token: token.to_string(),
        };
        match api.open(request).await {
            Ok(url) => ChangeRequestOutcome::Opened { url },
            Err(reason) => ChangeRequestOutcome::NotOpened(shorten(&reason.replace(token, "***"))),
        }
    }

    // ----- shared pieces ---------------------------------------------------

    fn network_protocols(&self) -> &'static str {
        match self.schemes {
            RemoteSchemes::HttpsOnly => "https",
            RemoteSchemes::HttpsAndLocal => "https:file",
        }
    }

    /// Refuses a remote the runner will not talk to.
    fn check_remote(&self, remote: &str) -> Result<(), String> {
        let shown_remote = narsor_shared::git::without_credentials(remote);
        if remote.is_empty()
            || remote.starts_with('-')
            || remote
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        {
            return Err(format!(
                "the workspace remote '{shown_remote}' is not a plain URL"
            ));
        }
        if remote.starts_with("https://") {
            let url = reqwest::Url::parse(remote)
                .map_err(|_| format!("the workspace remote '{shown_remote}' is not a valid URL"))?;
            if url.host_str().is_none() {
                return Err(format!("the workspace remote '{shown_remote}' has no host"));
            }
            if !url.username().is_empty() || url.password().is_some() || remote.contains('@') {
                return Err(
                    "the workspace remote has a user name or password in it; the runner does not use such a remote for repository work"
                        .to_string(),
                );
            }
            return Ok(());
        }
        let local = remote.starts_with('/') || remote.starts_with("file:///");
        if self.schemes == RemoteSchemes::HttpsAndLocal && local {
            return Ok(());
        }
        Err(format!(
            "the workspace remote '{shown_remote}' is not an https:// URL; repository work for the conductor uses https remotes only"
        ))
    }

    /// The arguments every git call starts with. `remote` selects the
    /// one-shot credential helper (when a token is declared for its
    /// forge).
    fn hardening(&self, remote: &str) -> Vec<String> {
        let mut args = vec![
            "-c".to_string(),
            "http.followRedirects=false".to_string(),
            "-c".to_string(),
            "core.hooksPath=/dev/null".to_string(),
            "-c".to_string(),
            "protocol.version=2".to_string(),
        ];
        if self.token_for(remote).is_some() {
            if let Some(helper) = self.credential_helper(remote) {
                args.extend([
                    "-c".to_string(),
                    // Resets the helpers of the global and the repository
                    // configuration: only the one below sees the token.
                    "credential.helper=".to_string(),
                    "-c".to_string(),
                    format!("credential.helper={helper}"),
                ]);
            }
        }
        args
    }

    /// The one-shot helper for `remote`: it prints the token only when git
    /// asks for the forge host of that remote.
    fn credential_helper(&self, remote: &str) -> Option<String> {
        let (_, host, _) = self.tokens.detect_provider(remote)?;
        one_shot_helper(&host)
    }

    fn token_for(&self, remote: &str) -> Option<&str> {
        let (provider, ..) = self.tokens.detect_provider(remote)?;
        self.tokens.for_provider(provider)
    }

    /// The default branch of the remote, and whether `branch` is on it.
    async fn inspect_remote(
        &self,
        site: &RepoSite,
        dirs: &RepoDirs,
        branch: Option<&str>,
    ) -> Result<RemoteView, Failure> {
        let mut args = self.hardening(&site.remote_url);
        args.extend([
            "ls-remote".to_string(),
            "--symref".to_string(),
            "--".to_string(),
            site.remote_url.clone(),
            "HEAD".to_string(),
        ]);
        if let Some(branch) = branch {
            args.push(format!("refs/heads/{branch}"));
        }
        let token = self.token_for(&site.remote_url);
        let run = self
            .git(&dirs.mirrors, self.network_protocols(), token, args)
            .await
            .map_err(Failure::Other)?;
        if !run.ok {
            return Err(classify(&run.stderr, token));
        }
        Ok(parse_ls_remote(&run.stdout, branch))
    }

    /// A fresh bare repository for one push. It is new for every push, so
    /// no earlier configuration (`url.*.insteadOf`, `credential.helper`,
    /// `pushurl`) can steer it; it is removed when the guard drops, on every
    /// exit path. Made with no template, so it holds no hook.
    async fn prepare_mirror(
        &self,
        site: &RepoSite,
        dirs: &RepoDirs,
    ) -> Result<MirrorGuard, String> {
        check_directory_name(&site.name)
            .map_err(|reason| format!("the repository name '{}' {reason}", shown(&site.name)))?;
        let mirror = dirs.mirrors.join(format!(
            "{}-{}.git",
            site.name,
            uuid::Uuid::new_v4().simple()
        ));
        let guard = MirrorGuard(mirror.clone());
        let mut init = self.hardening("");
        init.extend([
            "init".to_string(),
            "--bare".to_string(),
            "--quiet".to_string(),
            "--template=".to_string(),
            "--".to_string(),
            mirror.display().to_string(),
        ]);
        match self.git(&dirs.mirrors, "file", None, init).await {
            Ok(run) if run.ok => Ok(guard),
            Ok(run) => Err(format!(
                "the push mirror cannot be made: {}",
                shorten(&run.stderr)
            )),
            Err(error) => Err(error),
        }
    }

    /// Runs one git subprocess, as the module text says.
    async fn git(
        &self,
        cwd: &Path,
        protocols: &str,
        token: Option<&str>,
        args: Vec<String>,
    ) -> Result<GitOutput, String> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command = git_command(&refs, &self.access);
        for name in REPOSITORY_ENVS {
            command.env_remove(name);
        }
        command
            .env("GIT_ALLOW_PROTOCOL", protocols)
            .env("GIT_TERMINAL_PROMPT", "0")
            // Replace refs of a clone must not change the objects git reads.
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            // The failure text is sorted by its English words.
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match token {
            Some(token) => command.env(TOKEN_ENV, token),
            None => command.env_remove(TOKEN_ENV),
        };
        let mut command = tokio::process::Command::from(command);
        command.process_group(0).kill_on_drop(true);
        let child = command
            .spawn()
            .map_err(|error| format!("git cannot be started: {}", error.kind()))?;
        // Killed with the group when this call ends, however it ends.
        let _guard = GroupGuard::new(child.id());
        match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => Ok(GitOutput {
                ok: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
            Ok(Err(error)) => Err(format!("git failed: {}", error.kind())),
            Err(_) => Err(format!(
                "git did not finish within {} seconds and was stopped",
                self.timeout.as_secs()
            )),
        }
    }
}

/// A private push mirror; its directory is deleted when this drops.
struct MirrorGuard(PathBuf);

impl Drop for MirrorGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct GitOutput {
    ok: bool,
    stdout: String,
    stderr: String,
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// What `git ls-remote --symref` told of a remote.
#[derive(Debug, PartialEq, Eq)]
struct RemoteView {
    default_branch: Option<String>,
    branch_exists: bool,
}

fn parse_ls_remote(output: &str, branch: Option<&str>) -> RemoteView {
    let mut view = RemoteView {
        default_branch: None,
        branch_exists: false,
    };
    let wanted = branch.map(|branch| format!("refs/heads/{branch}"));
    for line in output.lines() {
        if let Some(symref) = line.strip_prefix("ref: refs/heads/") {
            view.default_branch = symref.split('\t').next().map(str::to_string);
        } else if let Some((_, name)) = line.split_once('\t') {
            if wanted.as_deref() == Some(name) {
                view.branch_exists = true;
            }
        }
    }
    view
}

/// The reason a push of `branch` is refused by name, if it is: the remote's
/// default branch, and the branches of the task.
fn refuse_protected(branch: &str, remote: &RemoteView, site: &RepoSite) -> Option<String> {
    if remote.default_branch.as_deref() == Some(branch) {
        return Some(format!(
            "'{branch}' is the default branch of the remote; only new branches are pushed"
        ));
    }
    // When the remote does not say, the usual names are protected anyway.
    if remote.default_branch.is_none() && matches!(branch, "main" | "master") {
        return Some(format!(
            "'{branch}' is probably the default branch of the remote; only new branches are pushed"
        ));
    }
    if site.task_branches.iter().any(|task| task == branch) {
        return Some(format!(
            "'{branch}' is a branch of the task; only new branches are pushed"
        ));
    }
    None
}

/// Why git failed, from what it said.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    NoCredentials,
    BranchExists,
    Other(String),
}

impl Failure {
    fn detail(&self) -> String {
        match self {
            Self::NoCredentials => {
                "the remote wants credentials the runner has not got".to_string()
            }
            Self::BranchExists => "the branch exists on the remote".to_string(),
            Self::Other(detail) => detail.clone(),
        }
    }
}

/// Sorts a failed git call by its text. `token` is taken out of the detail.
fn classify(text: &str, token: Option<&str>) -> Failure {
    let lower = text.to_ascii_lowercase();
    const NO_CREDENTIALS: [&str; 11] = [
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied",
        "invalid username or password",
        "access denied",
        "returned error: 401",
        "returned error: 403",
        "http 401",
        "http 403",
    ];
    if NO_CREDENTIALS.iter().any(|marker| lower.contains(marker)) {
        return Failure::NoCredentials;
    }
    if lower.contains("stale info") || lower.contains("already exists") {
        return Failure::BranchExists;
    }
    let mut detail = redact_credentials(text);
    if let Some(token) = token {
        detail = detail.replace(token, "***");
    }
    Failure::Other(shorten(&detail))
}

/// `text` on one line, without control characters, cut to a length the
/// conductor can read.
fn shorten(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut short: String = flat.chars().take(MESSAGE_LIMIT).collect();
    if flat.chars().count() > MESSAGE_LIMIT {
        short.push_str("...");
    }
    short
}

fn printable(text: &str) -> String {
    without_unsafe_chars(text).chars().take(300).collect()
}

fn shown(text: &str) -> String {
    without_unsafe_chars(text).chars().take(60).collect()
}

/// The branch `HEAD` of the clone names, read from the file, not from git.
/// Refuses a clone whose git internals could lead the fetch outside it:
/// alternates files, or symlinks in place of the object store, `HEAD` or
/// the refs.
fn check_clone_internals(clone: &Path) -> Result<(), String> {
    let git_dir = clone.join(".git");
    for name in ["objects/info/alternates", "objects/info/http-alternates"] {
        if std::fs::symlink_metadata(git_dir.join(name)).is_ok() {
            return Err(format!(
                "refused: the clone has a git alternates file ({name}); push is not possible"
            ));
        }
    }
    for name in ["commondir", "gitdir"] {
        if std::fs::symlink_metadata(git_dir.join(name)).is_ok() {
            return Err(format!(
                "refused: the clone has a .git/{name} file (linked worktree); push is not possible"
            ));
        }
    }
    for name in ["HEAD", "packed-refs"] {
        if let Ok(meta) = std::fs::symlink_metadata(git_dir.join(name)) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refused: .git/{name} of the clone is a symbolic link; push is not possible"
                ));
            }
        }
    }
    for name in ["objects", "refs"] {
        refuse_symlinks_below(&git_dir.join(name), name)?;
    }
    Ok(())
}

/// Refuses the path, or any entry below it, when it is a symbolic link.
fn refuse_symlinks_below(path: &Path, shown_name: &str) -> Result<(), String> {
    let refused = || {
        format!(
            "refused: .git/{shown_name} of the clone holds a symbolic link; push is not possible"
        )
    };
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Err(refused());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(path)
        .map_err(|_| format!("refused: .git/{shown_name} of the clone cannot be read"))?;
    for entry in entries.flatten() {
        refuse_symlinks_below(&entry.path(), shown_name)?;
    }
    Ok(())
}

fn head_branch(clone: &Path) -> Option<String> {
    let head = std::fs::read_to_string(clone.join(".git/HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_string)
}

/// A name for a directory below the clones directory.
pub fn check_directory_name(name: &str) -> Result<(), String> {
    let plain = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain {
        Ok(())
    } else {
        Err("is not a plain name (letters, digits, '.', '_' and '-', up to 64, not starting with '.' or '-')".to_string())
    }
}

/// A clone the conductor names must be a real directory below the clones
/// directory, with a real `.git` directory: not a link, not a file that
/// points elsewhere.
fn check_clone_dir(path: &Path) -> Result<(), String> {
    let is_dir = |path: &Path| {
        std::fs::symlink_metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
    };
    if !is_dir(path) {
        return Err("that clone does not exist, or is a link".to_string());
    }
    if !is_dir(&path.join(".git")) {
        return Err("that directory is not a git clone (no .git directory)".to_string());
    }
    Ok(())
}

/// Checks the name of a branch the conductor chooses, by the rules of
/// `git check-ref-format`, and a few more: no `refs/` prefix and no `HEAD`.
pub fn check_branch_name(name: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("is not a usable branch name: {why}"));
    if name.is_empty() {
        return bad("it is empty");
    }
    if name.len() > 200 {
        return bad("it is too long");
    }
    if name.starts_with('-') || name.starts_with('/') || name.ends_with('/') {
        return bad("it starts with '-' or '/', or ends with '/'");
    }
    if name == "@" || name == "HEAD" || name.starts_with("refs/") {
        return bad("it is reserved");
    }
    if name.contains("..") || name.contains("@{") || name.contains("//") {
        return bad("it holds '..', '@{' or '//'");
    }
    if name.ends_with('.') || name.ends_with(".lock") {
        return bad("it ends with '.' or '.lock'");
    }
    if name
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
    {
        return bad("it holds a space, a control character or one of ~ ^ : ? * [ \\");
    }
    if name
        .split('/')
        .any(|part| part.starts_with('.') || part.ends_with(".lock"))
    {
        return bad("a part of it starts with '.' or ends with '.lock'");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_credential_helper_prints_the_token_for_its_own_host_only() {
        let helper = one_shot_helper("github.com").expect("a plain host");
        let script = helper.trim_start_matches('!');
        let ask = |host: &str| {
            let mut child = std::process::Command::new("sh")
                .args(["-c", &format!("{script} get")])
                .env(TOKEN_ENV, "s3cret")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write as _;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(format!("protocol=https\nhost={host}\n\n").as_bytes())
                .unwrap();
            String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
        };

        assert!(ask("github.com").contains("password=s3cret"));
        assert_eq!(ask("evil.example"), "");
        assert_eq!(ask("github.com.evil.example"), "");
        assert!(one_shot_helper("a'; touch x; '").is_none());
    }

    #[test]
    fn only_plain_branch_names_pass() {
        for good in ["docs/follow-up", "fix_1", "a.b/c-d", "feature/x"] {
            assert!(check_branch_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "-x",
            "/x",
            "x/",
            "a..b",
            "a b",
            "a:b",
            "a^b",
            "a~1",
            "a?b",
            "a*b",
            "a[b",
            "a\\b",
            "a@{b",
            "x.lock",
            "x.",
            ".hidden",
            "a/.b",
            "a//b",
            "refs/heads/x",
            "HEAD",
            "@",
            "a\nb",
        ] {
            assert!(check_branch_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_failed_git_call_is_sorted_by_what_git_said() {
        let cases = [
            ("fatal: Authentication failed for 'https://h/x'", Failure::NoCredentials),
            ("fatal: could not read Username for 'https://h': terminal prompts disabled", Failure::NoCredentials),
            ("remote: Permission to a/b denied\nfatal: unable to access: The requested URL returned error: 403", Failure::NoCredentials),
            (" ! [rejected] x -> refs/heads/y (stale info)", Failure::BranchExists),
        ];
        for (text, expected) in cases {
            assert_eq!(classify(text, None), expected, "{text}");
        }
        match classify(
            "fatal: unable to access 'https://user:secret@h/x': boom",
            Some("tok"),
        ) {
            Failure::Other(detail) => assert!(!detail.contains("secret"), "{detail}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_forge_is_an_exact_known_host_or_a_declared_enterprise_host() {
        let tokens = RepositoryTokens::from_declared([
            ("GH_TOKEN", "t"),
            ("GITLAB_HOST", "GitLab.Corp.example:8443"),
        ]);
        assert_eq!(
            tokens.detect_provider("https://GitHub.com/acme/app.git"),
            Some((Provider::GitHub, "github.com".into(), "acme/app".into()))
        );
        assert_eq!(
            tokens.detect_provider("https://gitlab.corp.example:8443/g/sub/app.git"),
            Some((
                Provider::GitLab,
                "gitlab.corp.example:8443".into(),
                "g/sub/app".into()
            ))
        );
        for other in [
            "https://github.evil.example/a/b.git",
            "https://github.com.evil.example/a/b.git",
            "https://gitlab.example/a/b.git",
            "https://gitlab.corp.example/a/b.git",
            "https://git.example.com/a/b.git",
            "git@github.com:a/b.git",
            "/srv/repo",
        ] {
            assert_eq!(tokens.detect_provider(other), None, "{other}");
        }
    }

    #[test]
    fn the_rest_calls_target_the_default_branch_with_the_pushed_one() {
        let mut request = ChangeRequest {
            provider: Provider::GitHub,
            host: "github.com".into(),
            project: "acme/app".into(),
            source_branch: "docs/follow-up".into(),
            target_branch: "trunk".into(),
            title: "Docs".into(),
            description: "Text".into(),
            token: "t".into(),
        };
        let (url, body) = rest_call(&request).unwrap();
        assert_eq!(url.as_str(), "https://api.github.com/repos/acme/app/pulls");
        assert_eq!(body["head"], "docs/follow-up");
        assert_eq!(body["base"], "trunk");
        request.provider = Provider::GitLab;
        request.host = "gitlab.example.com".into();
        request.project = "g/sub/app".into();
        let (url, body) = rest_call(&request).unwrap();
        assert_eq!(
            url.as_str(),
            "https://gitlab.example.com/api/v4/projects/g%2Fsub%2Fapp/merge_requests"
        );
        assert_eq!(body["source_branch"], "docs/follow-up");
        assert_eq!(body["target_branch"], "trunk");
        assert!(
            !format!("{request:?}").contains("\"t\""),
            "the token is redacted"
        );
    }

    #[test]
    fn ls_remote_output_gives_the_default_branch_and_the_named_branch() {
        let output = "ref: refs/heads/trunk\tHEAD\nabc\tHEAD\nabc\trefs/heads/docs/x";
        assert_eq!(
            parse_ls_remote(output, Some("docs/x")),
            RemoteView {
                default_branch: Some("trunk".into()),
                branch_exists: true
            }
        );
        assert!(!parse_ls_remote(output, Some("docs")).branch_exists);
    }
}
