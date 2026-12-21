//! The list of branches a repository has on its remote: the real `git
//! ls-remote` run against a bare repository on disk, the command it spawns,
//! and the route and client that serve it, with a double in place of git.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use narsor_api_client::api::ClientError;
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_engine::registry::{
    ls_remote_command, BranchListError, BranchLister, GitBranchLister, ListingAccess,
    RepositoryEntry, RepositoryRegistry,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-branches-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A bare repository with the branches `main`, `develop` and `feature/x` and
/// the tag `v1`.
fn bare_repository(root: &Path) -> PathBuf {
    let work = root.join("work");
    let bare = root.join("origin.git");
    fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "--initial-branch=main"]);
    git(&work, &["commit", "--allow-empty", "-m", "first"]);
    git(&work, &["branch", "develop"]);
    git(&work, &["branch", "feature/x"]);
    git(&work, &["tag", "v1"]);
    git(
        root,
        &[
            "clone",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    bare
}

fn lister() -> GitBranchLister {
    GitBranchLister::new(Duration::from_secs(20))
}

#[test]
fn only_branches_are_listed_and_a_slash_stays_in_the_name() {
    let root = TempRoot::new();
    let bare = bare_repository(root.path());

    let mut branches = lister()
        .list_branches(bare.to_str().unwrap(), &ListingAccess::User)
        .unwrap();
    branches.sort();

    assert_eq!(branches, ["develop", "feature/x", "main"]);
}

#[test]
fn a_remote_that_cannot_be_reached_is_an_error_with_a_reason_not_an_empty_list() {
    let root = TempRoot::new();
    let missing = root.path().join("nowhere.git");

    let error = lister()
        .list_branches(missing.to_str().unwrap(), &ListingAccess::User)
        .unwrap_err();

    let BranchListError::Failed(reason) = error else {
        panic!("expected a failure, got {error:?}");
    };
    assert!(!reason.trim().is_empty());
}

#[test]
fn credentials_in_a_remote_never_reach_the_error_text() {
    let root = TempRoot::new();
    // Git repeats the path it could not open in its own message.
    let missing = root.path().join("s3cret@nowhere.git");

    let error = lister()
        .list_branches(missing.to_str().unwrap(), &ListingAccess::User)
        .unwrap_err();
    assert!(!error.to_string().contains("s3cret"), "{error}");

    for remote in [
        "https://user:s3cret@example.invalid/repo.git",
        "https://s3cret@example.invalid/repo.git",
        "ssh://user:s3cret@example.invalid/repo.git",
    ] {
        let error = lister()
            .list_branches(remote, &ListingAccess::User)
            .unwrap_err();
        assert!(!error.to_string().contains("s3cret"), "{remote}: {error}");
    }
}

#[test]
fn a_remote_git_would_read_as_an_option_or_a_command_is_refused_before_git_runs() {
    for remote in ["ext::sh -c id", "EXT::sh -c id", "-oProxyCommand=id", ""] {
        // A refusal is not what a failed git run looks like.
        assert!(
            matches!(
                lister().list_branches(remote, &ListingAccess::User),
                Err(BranchListError::Refused(_))
            ),
            "{remote:?} should be refused"
        );
    }
}

#[test]
fn an_ssh_or_plain_http_remote_is_listed_by_git_not_refused() {
    // `.invalid` never resolves, so git runs and fails without a network.
    for remote in [
        "git@example.invalid:acme/repo.git",
        "ssh://git@example.invalid/acme/repo.git",
        "http://example.invalid/acme/repo.git",
    ] {
        let read = lister().list_branches(remote, &ListingAccess::User);
        assert!(
            matches!(read, Err(BranchListError::Failed(_))),
            "{remote:?} should reach git, got {read:?}"
        );
    }
}

#[test]
fn the_command_uses_the_users_git_setup_and_never_waits_for_input() {
    let command = ls_remote_command("git@github.com:acme/repo.git", &ListingAccess::User).unwrap();

    assert_eq!(command.get_program(), "git");
    let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
    assert_eq!(
        args,
        ["ls-remote", "--heads", "--", "git@github.com:acme/repo.git"]
    );

    let envs: std::collections::HashMap<String, Option<String>> = command
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert_eq!(
        envs.get("GIT_TERMINAL_PROMPT")
            .cloned()
            .flatten()
            .as_deref(),
        Some("0")
    );
    for name in [
        "SSH_AUTH_SOCK",
        "HOME",
        "GIT_CONFIG_GLOBAL",
        "GIT_ALLOW_PROTOCOL",
    ] {
        assert!(
            !envs.contains_key(name),
            "{name} must stay as the server has it"
        );
    }
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        assert_eq!(
            envs.get("GIT_SSH_COMMAND").cloned().flatten().as_deref(),
            Some("ssh -o BatchMode=yes")
        );
    }
}

#[test]
fn a_set_remote_is_listed_with_none_of_the_users_git_setup() {
    let root = TempRoot::new();
    let home = root.path().join("home");
    let known_hosts = root.path().join("known_hosts");
    let access = ListingAccess::Pinned {
        home: home.clone(),
        known_hosts: known_hosts.clone(),
    };

    let command = ls_remote_command("git@github.com:acme/repo.git", &access).unwrap();

    let envs: std::collections::HashMap<String, Option<String>> = command
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert_eq!(envs["HOME"].as_deref(), home.to_str());
    assert_eq!(envs["SSH_AUTH_SOCK"], None, "the agent is removed");
    let ssh = envs["GIT_SSH_COMMAND"].clone().unwrap();
    assert!(ssh.contains("-F /dev/null"), "{ssh}");
    assert!(
        ssh.contains(&format!("UserKnownHostsFile='{}'", known_hosts.display())),
        "{ssh}"
    );
    assert!(matches!(
        ls_remote_command("/srv/acme/repo.git", &access),
        Err(BranchListError::Refused(_))
    ));
}

struct Double {
    answer: Result<Vec<String>, BranchListError>,
    asked: Mutex<Vec<String>>,
}

impl Double {
    fn answering(answer: Result<Vec<String>, BranchListError>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            asked: Mutex::new(Vec::new()),
        })
    }
}

impl BranchLister for Double {
    fn list_branches(
        &self,
        remote: &str,
        _access: &ListingAccess,
    ) -> Result<Vec<String>, BranchListError> {
        self.asked.lock().unwrap().push(remote.to_string());
        match &self.answer {
            Ok(branches) => Ok(branches.clone()),
            Err(BranchListError::TimedOut { limit }) => {
                Err(BranchListError::TimedOut { limit: *limit })
            }
            Err(BranchListError::Failed(reason)) => Err(BranchListError::Failed(reason.clone())),
            Err(BranchListError::Refused(reason)) => Err(BranchListError::Refused(reason.clone())),
        }
    }
}

async fn serve(root: &TempRoot, lister: Arc<Double>) -> ApiHandle {
    let catalog = root.path().join("catalog");
    fs::create_dir_all(&catalog).unwrap();
    // The owner routes of the control plane exist only with a control plane.
    let state = root.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let control = ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(&state)),
        crate::environment_support::seeded_resolver(&state),
    );
    let registry = RepositoryRegistry::new(&catalog);
    registry
        .add(RepositoryEntry::new(
            "acme-api",
            "https://example.com/acme/api.git",
        ))
        .unwrap();
    start_with_services(
        catalog,
        ApiServices {
            control: Some(Arc::new(control)),
            branch_lister: Some(lister),
            ..ApiServices::default()
        },
    )
    .await
    .expect("start the server")
}

#[tokio::test]
async fn the_client_gets_the_branch_names_of_a_registered_repository() {
    let root = TempRoot::new();
    let double = Double::answering(Ok(vec!["main".into(), "feature/x".into()]));
    let server = serve(&root, Arc::clone(&double)).await;

    let response = server
        .client()
        .control_repository_branches("acme-api")
        .await
        .unwrap();

    assert_eq!(response.branches, ["main", "feature/x"]);
    assert_eq!(
        *double.asked.lock().unwrap(),
        ["https://example.com/acme/api.git"],
        "the remote comes from the registry, not from the request"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn an_unknown_repository_is_not_found_and_git_is_not_asked() {
    let root = TempRoot::new();
    let double = Double::answering(Ok(vec![]));
    let server = serve(&root, Arc::clone(&double)).await;

    let error = server
        .client()
        .control_repository_branches("nope")
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::NotFound), "{error:?}");
    assert!(double.asked.lock().unwrap().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn a_failed_listing_reaches_the_client_as_an_error_with_the_reason() {
    let root = TempRoot::new();
    let server = serve(
        &root,
        Double::answering(Err(BranchListError::Failed(
            "fatal: could not read\u{1b}[31m from remote".into(),
        ))),
    )
    .await;

    let error = server
        .client()
        .control_repository_branches("acme-api")
        .await
        .unwrap_err();

    let ClientError::Degraded { message, .. } = error else {
        panic!("expected an error with a reason, got {error:?}");
    };
    assert!(message.contains("could not read"), "{message}");
    assert!(!message.contains('\u{1b}'), "{message:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn a_listing_that_runs_out_of_time_names_the_limit() {
    let root = TempRoot::new();
    let server = serve(
        &root,
        Double::answering(Err(BranchListError::TimedOut {
            limit: Duration::from_secs(20),
        })),
    )
    .await;

    let error = server
        .client()
        .control_repository_branches("acme-api")
        .await
        .unwrap_err();

    let ClientError::Degraded { message, .. } = error else {
        panic!("expected an error with a reason, got {error:?}");
    };
    assert!(message.contains("20 s"), "{message}");
    server.shutdown().await;
}

#[tokio::test]
async fn a_remote_the_server_refuses_is_a_request_error_with_the_reason() {
    let root = TempRoot::new();
    let server = serve(
        &root,
        Double::answering(Err(BranchListError::Refused("not an https URL".into()))),
    )
    .await;

    let error = server
        .client()
        .control_repository_branches("acme-api")
        .await
        .unwrap_err();

    let ClientError::Request { message, .. } = error else {
        panic!("expected a request error, got {error:?}");
    };
    assert!(message.contains("not an https URL"), "{message}");
    server.shutdown().await;
}
