//! The fetch of a shared catalog set: a shallow fetch of one ref into a
//! temporary folder, behind the [`SetFetcher`] trait.
//!
//! [`GitSetFetcher`] runs `git` with one of two kinds of access:
//!
//! | | Pinned (the server) | Owner (a client) |
//! | --- | --- | --- |
//! | constructor | [`GitSetFetcher::new`] | [`GitSetFetcher::with_owner_access`] |
//! | configuration, credential helpers, SSH setup | none ([`GitAccess::PinnedOnly`]) | the owner's, for the fetch step only ([`crate::git::owner`]) |
//! | fetch secret of the registration | used | not read |
//! | SSH host keys | recorded in the server's own file | the owner's |
//!
//! Both speak `https` and `ssh` only and follow no redirect. The URL must be
//! `https://` or an SSH remote, to any host ([`check_git_remote`]). That is a
//! check of the text as it is registered, before git starts, because this
//! text is what the owner agreed to and what `set.json` records. A
//! `url.*.insteadOf` of the owner can still change it: that is their own
//! choice, and git applies the limit to `https` and `ssh` again to the result.
//!
//! Every step but the fetch runs without a configuration in both cases. So a
//! filter that the `.gitattributes` of the set names, such as git-lfs, is not
//! defined at the checkout: the file stays as it is in the commit.
//!
//! The rest is about pinned access. The fetch secret is a token, a user name and password, or an SSH key
//! ([`PreparedSecret`]). A token or a password reaches git only through the
//! one-shot credential helper on a file path, never as an argument or a
//! variable. An SSH key is copied to a private file below
//! [`SetGitFiles::key_dir`] for the fetch step and removed after it.
//!
//! SSH checks host keys against the server's own known-hosts file
//! ([`SetGitFiles::known_hosts`]): the first connection to a host records
//! its key (`accept-new`), and a later different key stops the fetch with
//! [`FetchError::HostKey`], which names the command that forgets the key.
//!
//! A fetch has no size limit. Each git command ends within a time limit:
//! [`FETCH_STEP_LIMIT`] for the fetch step, [`DEFAULT_COMMAND_LIMIT`] for
//! each other step. Only a fetch step that may ask a person has none. No message carries the credentials of the URL.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use narsor_shared::cancel::CancelToken;
use narsor_shared::git::{check_git_remote, RemoteKind, RemoteWording};
use thiserror::Error;

use crate::git::bounded_run::{run_bounded_until, Finished, Stopped};
use crate::git::command::{
    check_ref, check_remote, git_command_with, redact_credentials, redact_remote, GitAccess,
};
use crate::git::error::WorkspaceError;
use crate::git::git_secret::PreparedSecret;
use crate::git::git_ssh::{registered_host_key_problem, GitSsh, HostKeyProblem, KnownHostsMode};
use crate::git::owner::{needed_an_answer, OwnerGit, Prompts, REPOSITORY_ENVS};
use narsor_shared::git::known_hosts::host_pattern;

/// The time limit of each git command of a fetch but the fetch step.
pub const DEFAULT_COMMAND_LIMIT: Duration = Duration::from_secs(120);

/// The time limit of the fetch step, which downloads the commit.
pub const FETCH_STEP_LIMIT: Duration = Duration::from_secs(10 * 60);

/// Why a fetch did not give a commit. No message carries credentials.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FetchError {
    /// The URL, the ref or the secret is not one Narsor fetches with;
    /// git did not run.
    #[error("{0}")]
    Refused(String),
    /// A git command passed its time limit and was stopped.
    #[error("git {step} did not end within {} s and was stopped", .limit.as_secs())]
    TimedOut {
        /// The git command: `fetch`, `checkout`, ...
        step: &'static str,
        /// The time limit it passed.
        limit: Duration,
    },
    /// The caller cancelled the fetch, and its git is gone.
    #[error("the fetch was cancelled")]
    Cancelled,
    /// `ssh` refused the host key of the remote.
    #[error("{}", host_key_text(.problem, .known_hosts))]
    HostKey {
        /// What `ssh` reported.
        problem: HostKeyProblem,
        /// The file with the recorded keys.
        known_hosts: PathBuf,
    },
    /// The git host gave no access without a question, and a fetch in the
    /// background does not ask. The text is what git said.
    #[error(
        "the git host needs an answer (a password, a passphrase or the check of a new host \
         key), and a check in the background does not ask; a manual check in a terminal can \
         ask: {0}"
    )]
    NeedsAnswer(String),
    /// Git ran and failed, or could not be run.
    #[error("{0}")]
    Failed(String),
}

/// The command that removes the recorded key of `host` and `port` from
/// `known_hosts`, as a person types it on the computer with that file.
fn forget_host_key_command(host: &str, port: u16, known_hosts: &Path) -> String {
    let quoted = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    format!(
        "ssh-keygen -R {} -f {}",
        quoted(&host_pattern(host, port)),
        quoted(&known_hosts.to_string_lossy())
    )
}

fn host_key_text(problem: &HostKeyProblem, known_hosts: &Path) -> String {
    match problem {
        HostKeyProblem::Changed { host, port } => format!(
            "{problem}. If the key changed on purpose, forget the recorded key with `{}` and \
             update the set again",
            forget_host_key_command(host, *port, known_hosts)
        ),
        HostKeyProblem::Unknown { .. } => {
            format!("{problem}, and the server could not record it in its known-hosts file")
        }
    }
}

/// Fetches one commit of a set repository into a folder.
pub trait SetFetcher: Send + Sync {
    /// Fetches `git_ref` (`None`: the default branch) of `url` into the
    /// empty folder `target` and checks it out. `credential_file` holds the
    /// fetch secret. Returns the full id of the commit that is checked out.
    fn fetch(
        &self,
        url: &str,
        git_ref: Option<&str>,
        credential_file: Option<&Path>,
        target: &Path,
    ) -> Result<String, FetchError>;

    /// Whether the fetch uses the secret that the registration names.
    fn uses_registered_secret(&self) -> bool {
        true
    }
}

/// The URLs a [`GitSetFetcher`] fetches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemotePolicy {
    /// Only an `https://` URL or an SSH remote, to any host.
    HttpsOrSsh,
    /// Also a path on this disk, for tests against a local bare repository.
    /// Git still runs with none of the user's own git setup.
    LocalPathsForTests,
}

/// The files the set fetch keeps in the server's state, beside the set
/// statuses. None of the names ends in `.json`, so none is read as a
/// status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetGitFiles {
    /// The HOME git runs with: a folder that holds nothing of the user's.
    pub home: PathBuf,
    /// The SSH host keys the server recorded.
    pub known_hosts: PathBuf,
    /// Where the private copy of an SSH key secret lives during a fetch.
    pub key_dir: PathBuf,
}

impl SetGitFiles {
    /// Removes SSH key copies that a stopped server left behind. Run it
    /// before the first fetch, while no fetch runs.
    pub fn sweep_key_copies(&self) -> std::io::Result<()> {
        match fs::remove_dir_all(&self.key_dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// The files below `dir`: `git-home/`, `known_hosts` and `ssh-keys/`.
    pub fn under(dir: &Path) -> Self {
        Self {
            home: dir.join("git-home"),
            known_hosts: dir.join("known_hosts"),
            key_dir: dir.join("ssh-keys"),
        }
    }
}

/// Whose access a fetch has.
#[derive(Debug, Clone)]
enum SetAccess {
    /// Only the fetch secret of the set, with the files of the server.
    Pinned(SetGitFiles),
    /// The git setup of the person whose computer this is.
    Owner(Prompts),
}

/// The access of one fetch, with its secret prepared.
enum ReadyAccess {
    Pinned(PreparedSecret),
    Owner(Prompts),
}

/// The [`SetFetcher`] that runs `git`.
#[derive(Debug, Clone)]
pub struct GitSetFetcher {
    access: SetAccess,
    policy: RemotePolicy,
    cancel: CancelToken,
}

impl GitSetFetcher {
    /// A fetcher for a server: `https://` and SSH remotes only. The folders
    /// of `files` are made when missing.
    pub fn new(files: SetGitFiles) -> Self {
        Self {
            access: SetAccess::Pinned(files),
            policy: RemotePolicy::HttpsOrSsh,
            cancel: CancelToken::default(),
        }
    }

    /// A fetcher for a client on the owner's computer, with the owner's git
    /// configuration and SSH agent. `prompts` says whether git may ask.
    pub fn with_owner_access(prompts: Prompts) -> Self {
        Self {
            access: SetAccess::Owner(prompts),
            policy: RemotePolicy::HttpsOrSsh,
            cancel: CancelToken::default(),
        }
    }

    /// The same fetcher, whose git `cancel` stops.
    pub fn cancelled_by(self, cancel: CancelToken) -> Self {
        Self { cancel, ..self }
    }

    /// A fetcher that also reads a repository at a path on this disk, for
    /// tests. Never use it for a server.
    pub fn for_local_tests(files: SetGitFiles) -> Self {
        Self {
            policy: RemotePolicy::LocalPathsForTests,
            ..Self::new(files)
        }
    }

    /// The kind of the remote `url`, when the shared policy knows it (a
    /// local path of a test has none), or the refusal.
    fn check(&self, url: &str, git_ref: Option<&str>) -> Result<Option<RemoteKind>, FetchError> {
        check_remote("", url).map_err(refusal)?;
        let kind = match self.policy {
            RemotePolicy::HttpsOrSsh => Some(
                check_git_remote(url, &RemoteWording::CATALOG_SET).map_err(FetchError::Refused)?,
            ),
            RemotePolicy::LocalPathsForTests => {
                check_git_remote(url, &RemoteWording::CATALOG_SET).ok()
            }
        };
        if let Some(git_ref) = git_ref {
            check_ref("", git_ref).map_err(refusal)?;
        }
        Ok(kind)
    }

    /// `git <args>` in `target` with pinned access, or with no access at all
    /// for the local steps of an owner's fetch.
    fn command(
        &self,
        target: &Path,
        args: &[&str],
        key: Option<&Path>,
    ) -> Result<Command, FetchError> {
        let target = target.to_string_lossy();
        let mut all = vec!["-C", target.as_ref()];
        all.extend_from_slice(args);
        let (home, ssh) = match &self.access {
            SetAccess::Pinned(files) => (
                files.home.clone(),
                GitSsh {
                    known_hosts: Some(KnownHostsMode::AcceptNew {
                        file: files.known_hosts.clone(),
                    }),
                    isolate_user_ssh: true,
                },
            ),
            // No folder: also the attributes file of the HOME is not read.
            SetAccess::Owner(_) => (PathBuf::from("/dev/null"), GitSsh::default()),
        };
        let mut command = git_command_with(&all, &GitAccess::PinnedOnly { home }, &ssh, key)
            .map_err(|error| FetchError::Refused(error.to_string()))?;
        for name in REPOSITORY_ENVS {
            command.env_remove(name);
        }
        // English messages, whatever the server's locale.
        command.env("LC_ALL", "C");
        if self.policy == RemotePolicy::LocalPathsForTests {
            command.env("GIT_ALLOW_PROTOCOL", "file");
        }
        Ok(command)
    }

    /// Runs one git command in `target` within `limit`; its stdout.
    fn run(&self, step: &'static str, target: &Path, git: Step<'_>) -> Result<String, FetchError> {
        let ended = run_bounded_until(
            self.command(target, git.args, git.key)?,
            git.limit,
            &self.cancel,
        );
        let finished = ended_by_itself(ended, step, git.limit)?;
        // The owner's own access has ssh's own messages and files.
        if let (false, SetAccess::Pinned(files)) = (finished.success, &self.access) {
            if let Some(problem) = registered_host_key_problem(&finished.stderr, git.ssh_host) {
                return Err(FetchError::HostKey {
                    problem,
                    known_hosts: files.known_hosts.clone(),
                });
            }
        }
        output_of(finished, step, git.url)
    }

    /// The fetch step with the owner's access.
    fn fetch_as_owner(
        &self,
        prompts: Prompts,
        url: &str,
        wanted: &str,
        target: &Path,
    ) -> Result<(), FetchError> {
        let git =
            OwnerGit::read_until(target, prompts, self.cancel.clone()).map_err(|problem| {
                if self.cancel.is_cancelled() {
                    return FetchError::Cancelled;
                }
                FetchError::Failed(redact_remote(&problem, url))
            })?;
        let ended = git.run(&fetch_args(url, wanted), FETCH_STEP_LIMIT);
        let finished = ended_by_itself(ended, "fetch", FETCH_STEP_LIMIT)?;
        let needs_answer =
            prompts == Prompts::Never && !finished.success && needed_an_answer(&finished.stderr);
        match output_of(finished, "fetch", url) {
            Err(FetchError::Failed(reason)) if needs_answer => Err(FetchError::NeedsAnswer(reason)),
            other => other.map(drop),
        }
    }

    /// What the fetch step needs, checked before git runs.
    fn ready_access(
        &self,
        kind: Option<&RemoteKind>,
        credential_file: Option<&Path>,
    ) -> Result<ReadyAccess, FetchError> {
        let files = match &self.access {
            SetAccess::Pinned(files) => files,
            SetAccess::Owner(prompts) => return Ok(ReadyAccess::Owner(*prompts)),
        };
        make_folders(files)?;
        PreparedSecret::prepare(credential_file, kind, Some(&files.key_dir))
            .map(ReadyAccess::Pinned)
            .map_err(|error| FetchError::Refused(format!("the fetch secret: {error}")))
    }

    /// The fetch step with the fetch secret of the set.
    fn fetch_pinned(
        &self,
        secret: &PreparedSecret,
        kind: Option<&RemoteKind>,
        url: &str,
        wanted: &str,
        target: &Path,
    ) -> Result<(), FetchError> {
        let mut args: Vec<&str> = secret.config_args();
        args.extend(fetch_args(url, wanted));
        let step = Step {
            args: &args,
            url,
            key: secret.key(),
            limit: FETCH_STEP_LIMIT,
            ssh_host: match kind {
                Some(RemoteKind::Ssh { host, port }) => Some((host.as_str(), *port)),
                _ => None,
            },
        };
        self.run("fetch", target, step).map(drop)
    }
}

/// Makes the folders that git and `ssh` write to with pinned access.
fn make_folders(files: &SetGitFiles) -> Result<(), FetchError> {
    for dir in [Some(files.home.as_path()), files.known_hosts.parent()]
        .into_iter()
        .flatten()
    {
        fs::create_dir_all(dir).map_err(|error| {
            FetchError::Failed(format!(
                "could not make the folder '{}': {error}",
                dir.display()
            ))
        })?;
    }
    Ok(())
}

/// The arguments that fetch the one commit `wanted` of `url`.
fn fetch_args<'a>(url: &'a str, wanted: &'a str) -> [&'a str; 8] {
    [
        "fetch",
        "--depth",
        "1",
        "--no-tags",
        "--quiet",
        "--",
        url,
        wanted,
    ]
}

fn ended_by_itself(
    ended: Result<Finished, Stopped>,
    step: &'static str,
    limit: Duration,
) -> Result<Finished, FetchError> {
    ended.map_err(|stopped| match stopped {
        Stopped::Cancelled => FetchError::Cancelled,
        Stopped::TimedOut => FetchError::TimedOut { step, limit },
        Stopped::Spawn(error) => FetchError::Failed(format!("could not run git: {error}")),
        Stopped::Wait(error) => FetchError::Failed(format!("could not wait for git: {error}")),
    })
}

/// The stdout of a git command, or why it failed, without the credentials
/// of `url`.
fn output_of(finished: Finished, step: &str, url: &str) -> Result<String, FetchError> {
    if !finished.success {
        return Err(FetchError::Failed(redact_remote(
            &finished.failure_text(Some(step)),
            url,
        )));
    }
    // No step of a fetch prints much; a cut answer is not trusted.
    if finished.stdout_cut {
        return Err(FetchError::Failed(format!(
            "the output of git {step} was too long"
        )));
    }
    Ok(finished.stdout.trim().to_string())
}

/// One git command of a fetch: its arguments, the SSH key it may use and
/// its time limit.
struct Step<'a> {
    args: &'a [&'a str],
    url: &'a str,
    key: Option<&'a Path>,
    limit: Duration,
    /// The host and port of the registered SSH URL, if any.
    ssh_host: Option<(&'a str, u16)>,
}

impl<'a> Step<'a> {
    fn local(args: &'a [&'a str], url: &'a str) -> Self {
        Self {
            args,
            url,
            key: None,
            limit: DEFAULT_COMMAND_LIMIT,
            ssh_host: None,
        }
    }
}

impl SetFetcher for GitSetFetcher {
    fn fetch(
        &self,
        url: &str,
        git_ref: Option<&str>,
        credential_file: Option<&Path>,
        target: &Path,
    ) -> Result<String, FetchError> {
        let kind = self.check(url, git_ref)?;
        let access = self.ready_access(kind.as_ref(), credential_file)?;

        self.run("init", target, Step::local(&["init", "--quiet"], url))?;

        let wanted = git_ref.unwrap_or("HEAD");
        // The SSH key copy goes with the secret, at the end of the step.
        match access {
            ReadyAccess::Pinned(secret) => {
                self.fetch_pinned(&secret, kind.as_ref(), url, wanted, target)
            }
            ReadyAccess::Owner(prompts) => self.fetch_as_owner(prompts, url, wanted, target),
        }
        .map_err(|error| with_commit_advice(error, git_ref))?;

        self.run(
            "checkout",
            target,
            Step::local(&["checkout", "--quiet", "--detach", "FETCH_HEAD"], url),
        )?;
        self.run(
            "rev-parse",
            target,
            Step::local(&["rev-parse", "HEAD"], url),
        )
    }

    fn uses_registered_secret(&self) -> bool {
        matches!(self.access, SetAccess::Pinned(_))
    }
}

fn refusal(error: WorkspaceError) -> FetchError {
    match error {
        WorkspaceError::UnsafeRemote { remote, reason, .. } => {
            FetchError::Refused(format!("the URL '{remote}' is refused: {reason}"))
        }
        WorkspaceError::UnsafeRef {
            git_ref, reason, ..
        } => FetchError::Refused(format!("the ref '{git_ref}' is refused: {reason}")),
        other => FetchError::Refused(redact_credentials(&other.to_string())),
    }
}

/// A failed fetch of a full commit id: some git hosts refuse it.
fn with_commit_advice(error: FetchError, git_ref: Option<&str>) -> FetchError {
    match (error, git_ref) {
        (FetchError::Failed(reason), Some(git_ref)) if is_full_commit_id(git_ref) => {
            FetchError::Failed(format!(
                "{reason}; a fetch of a full commit id needs a git host that allows it: \
                 use a branch or a tag"
            ))
        }
        (error, _) => error,
    }
}

fn is_full_commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::process::Stdio;

    use super::*;

    #[test]
    fn a_host_key_problem_names_only_the_registered_host() {
        let changed =
            "Host key for git.example.com has changed and you have requested strict checking.\n";
        let forged = "Host key for evil.example;rm -rf ~ has changed and you have requested strict checking.\n";

        assert_eq!(
            registered_host_key_problem(changed, Some(("Git.Example.com", 22))),
            Some(HostKeyProblem::Changed {
                host: "Git.Example.com".to_string(),
                port: 22
            })
        );
        // Another host in the text, or no SSH remote at all: a plain failure.
        assert_eq!(
            registered_host_key_problem(forged, Some(("git.example.com", 22))),
            None
        );
        assert_eq!(
            registered_host_key_problem(changed, Some(("git.example.com", 2222))),
            None
        );
        assert_eq!(registered_host_key_problem(changed, None), None);
    }

    #[test]
    fn the_sweep_removes_key_copies_a_stopped_server_left() {
        let dir = std::env::temp_dir().join(format!("narsor-set-sweep-{}", uuid::Uuid::new_v4()));
        let files = SetGitFiles::under(&dir);
        fs::create_dir_all(files.key_dir.join("ssh-key-old")).unwrap();
        fs::write(files.key_dir.join("ssh-key-old/id"), "key").unwrap();

        files.sweep_key_copies().unwrap();
        files.sweep_key_copies().unwrap();

        assert!(!files.key_dir.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_token_and_a_user_name_and_password_reach_git_through_the_credential_helper() {
        let dir = std::env::temp_dir().join(format!("narsor-set-fetch-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let files = SetGitFiles::under(&dir);
        make_folders(&files).unwrap();
        let fetcher = GitSetFetcher::new(files);
        // A token file from before (R6) and a user name and password.
        let cases = [
            ("t0ken\n", ["username=x-access-token", "password=t0ken"]),
            (
                "username=ann\npassword=s3cret\n",
                ["username=ann", "password=s3cret"],
            ),
        ];
        for (value, expected) in cases {
            let file = dir.join("secret");
            fs::write(&file, value).unwrap();
            let secret =
                PreparedSecret::prepare(Some(&file), Some(&RemoteKind::Https), None).unwrap();
            let mut args = secret.config_args();
            args.extend(["credential", "fill"]);

            let mut command = fetcher.command(&dir, &args, None).unwrap();
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"protocol=https\nhost=git.example.com\n\n")
                .unwrap();
            let output = child.wait_with_output().unwrap();

            let answer = String::from_utf8_lossy(&output.stdout);
            for line in expected {
                assert!(answer.lines().any(|got| got == line), "{line} in {answer}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
