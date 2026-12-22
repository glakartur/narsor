//! What `narsor-controller local` refuses from a control plane beyond this
//! machine (R17, KTD14).
//!
//! Such a server is not trusted with this computer. It names tasks, and a
//! task's launch spec reaches the runner as written, so before anything of
//! a task is created the spec is checked:
//!
//! * a host directory to copy as the workspace must lie inside the
//!   controller's storage once symlinks and `..` are resolved — the server
//!   picks no directory of the user's;
//! * a Git workspace is cloned over `https://` or SSH only — never a path,
//!   a `file://` remote or a `<transport>::` form, which would clone a
//!   repository of the user's disk or make git run a command; the runner
//!   is also started so that the clone uses none of the user's own git
//!   configuration and credentials, only the pinned one;
//! * in the `approve` mode ([`AddressMode`]) a repository address is cloned
//!   only once it is approved on this computer ([`AddressApprovals`]): the
//!   launch waits until then ([`UntrustedServer::addresses`]), and an
//!   `https` address with a user name or password is refused. The `trust`
//!   mode turns off only this rule, none of the others;
//! * a secret goes only into an environment variable a harness or tool the
//!   runner supports reads ([`ALLOWED_SECRET_ENVS`]), or one the user allowed
//!   with `--allow-env` — never `PATH`, `LD_PRELOAD` or the like;
//! * a secret file must be a relative path without `..`, inside the private
//!   HOME (the runner refuses the others too);
//! * the same holds for the task image: its secrets and those of its
//!   components, and the HOME target of every component's `home` copy;
//! * a component of a published image copies no host file into HOME at all:
//!   the server picks no file of the user's.
//!
//! The runner program is fixed (`narsor-runner` beside the controller) and
//! the spec has no unknown fields (the runner reads it with
//! `deny_unknown_fields`). None of this keeps a task's own code — what a
//! harness runs — from reading the user's files: a task runs as the user,
//! without a container.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use narsor_controller_runtime::backend::PreLaunch;
use narsor_model::domain::{
    GitIdentity, PinnedImageComponent, SecretDelivery, TaskLaunchSpec, TaskRepositorySource,
};
use narsor_shared::git::{check_git_remote, RemoteWording};

use super::address_approvals::{approval_problem, describe, shell_quoted, AddressApprovals};

/// The variables a secret may be delivered as without `--allow-env`: the
/// credentials of the harnesses and tools the runner supports.
pub const ALLOWED_SECRET_ENVS: [&str; 6] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
];

/// What the controller does with a repository address the server sends
/// (`controller.local.remote_repositories`).
#[derive(Debug, Clone)]
pub enum AddressMode {
    /// Every address the shared remote policy accepts is cloned.
    Trust,
    /// An address is cloned once it is approved here; until then the
    /// launch waits.
    Approve(AddressApprovals),
}

/// The checks for one controller's storage and allowed variables.
#[derive(Debug, Clone)]
pub struct UntrustedServer {
    storage: PathBuf,
    allowed_envs: BTreeSet<String>,
    addresses: AddressMode,
}

impl UntrustedServer {
    /// Checks against `storage` (which must exist) and the built-in
    /// variables plus `extra_envs`, with the repository addresses treated
    /// as `addresses` says.
    pub fn new(
        storage: &Path,
        extra_envs: &[String],
        addresses: AddressMode,
    ) -> std::io::Result<Self> {
        Ok(Self {
            storage: storage.canonicalize()?,
            allowed_envs: ALLOWED_SECRET_ENVS
                .iter()
                .map(|name| name.to_string())
                .chain(extra_envs.iter().cloned())
                .collect(),
            addresses,
        })
    }

    /// Whether the working runner of `spec` may clone its repositories:
    /// the shared remote policy first (a refusal), then, in the `approve`
    /// mode, an `https` address with a user-info part is refused and every
    /// address not approved makes the launch wait. Unapproved addresses are
    /// recorded as pending, and each new one is announced once on stderr
    /// with the command that approves it.
    ///
    /// Called before the runner credential is issued and again before the
    /// workload is created; the approvals are read each time, so a withdrawn
    /// approval stops the next launch.
    pub fn addresses(&self, spec: &TaskLaunchSpec) -> PreLaunch {
        let remotes: Vec<&GitIdentity> = git_identities(spec).collect();
        for identity in &remotes {
            if let Err(reason) = check_remote(identity) {
                return PreLaunch::Refuse { reason };
            }
        }
        let AddressMode::Approve(approvals) = &self.addresses else {
            return PreLaunch::Proceed;
        };
        for identity in &remotes {
            if let Some(reason) = approval_problem(&identity.remote_url) {
                return PreLaunch::Refuse { reason };
            }
        }
        let addresses: Vec<String> = remotes
            .iter()
            .map(|identity| identity.remote_url.clone())
            .collect();
        if addresses.is_empty() {
            return PreLaunch::Proceed;
        }
        let unapproved = match approvals.record_pending(&addresses) {
            Ok(unapproved) => unapproved,
            Err(problem) => {
                return PreLaunch::Wait {
                    detail: format!(
                        "waiting for the repository address approvals on the controller's \
                         computer, which cannot be read: {problem}"
                    ),
                }
            }
        };
        for address in &unapproved.new {
            eprintln!(
                "narsor-controller: a task needs repository address {} ({}), which is not \
                 approved on this computer; the task waits. Approve it with: narsor-cli \
                 repository-address approve {}",
                shell_quoted(address),
                describe(address),
                shell_quoted(address)
            );
        }
        if unapproved.all.is_empty() {
            return PreLaunch::Proceed;
        }
        let listed: Vec<String> = unapproved
            .all
            .iter()
            .map(|address| shell_quoted(address))
            .collect();
        PreLaunch::Wait {
            detail: format!(
                "waiting for approval of {} on the controller's computer",
                listed.join(", ")
            ),
        }
    }

    /// Why `spec` is refused, if it is.
    pub fn check(&self, spec: &TaskLaunchSpec) -> Result<(), String> {
        for repository in &spec.workspace.repositories {
            match &repository.source {
                TaskRepositorySource::Local { path } => self.check_directory(path)?,
                TaskRepositorySource::Git(identity) => check_remote(identity)?,
            }
        }
        let Some(environment) = spec.pinned_environment() else {
            return Ok(());
        };
        for secret in &environment.secrets {
            self.check_delivery(&secret.name, &secret.delivery)?;
        }
        let copies = |component: &&PinnedImageComponent| !component.home.is_empty();
        if let Some(component) = environment.image_components.iter().find(copies) {
            return Err(format!(
                "component '{}' copies host files into HOME, which a control plane beyond this \
                 machine may not ask for",
                component.name
            ));
        }
        let Some(image) = &environment.task_image else {
            return Ok(());
        };
        for secret in image.all_secrets() {
            self.check_delivery(&secret.name, &secret.delivery)?;
        }
        for component in &image.components {
            for home in &component.home {
                // The target follows the rule of a secret file.
                if let Some(problem) = SecretDelivery::File(home.to.clone()).problem() {
                    return Err(format!(
                        "component '{}' copies '{}' to {problem}",
                        component.name, home.from
                    ));
                }
            }
        }
        Ok(())
    }

    /// Refuses a secret delivered as a variable not allowed here, or as a
    /// file outside the private HOME.
    fn check_delivery(&self, name: &str, delivery: &SecretDelivery) -> Result<(), String> {
        match delivery {
            SecretDelivery::Env(variable) if !self.allowed_envs.contains(variable) => Err(format!(
                "secret '{name}' would be delivered as environment variable '{variable}', which \
                 this controller does not allow; allow it with --allow-env {variable}"
            )),
            SecretDelivery::Env(_) => Ok(()),
            SecretDelivery::File(_) => match delivery.problem() {
                Some(problem) => Err(format!("secret '{name}': {problem}")),
                None => Ok(()),
            },
        }
    }

    fn check_directory(&self, path: &str) -> Result<(), String> {
        let refuse = |reason: &str| {
            Err(format!(
                "the local workspace '{path}' {reason}; a control plane beyond this machine may \
                 only name directories inside {}",
                self.storage.display()
            ))
        };
        let Ok(canonical) = Path::new(path).canonicalize() else {
            return refuse("does not exist");
        };
        if !canonical.starts_with(&self.storage) {
            return refuse("lies outside the controller's storage");
        }
        Ok(())
    }
}

/// The Git repositories of `spec`'s workspace.
fn git_identities(spec: &TaskLaunchSpec) -> impl Iterator<Item = &GitIdentity> {
    spec.workspace
        .repositories
        .iter()
        .filter_map(|repository| match &repository.source {
            TaskRepositorySource::Git(identity) => Some(identity.as_ref()),
            TaskRepositorySource::Local { .. } => None,
        })
}

/// Refuses a Git remote other than an `https://` URL or an SSH remote.
fn check_remote(identity: &GitIdentity) -> Result<(), String> {
    check_git_remote(&identity.remote_url, &RemoteWording::UNTRUSTED_SERVER).map(|_| ())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::local::paths::ControllerStatePaths;
    use narsor_model::domain::{
        ResolvedEnvironment, ResourceProfile, SecretReference, TaskRepository, TaskWorkspace,
    };

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "narsor-untrusted-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(dir.join("storage")).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn spec(workspace: TaskWorkspace, secrets: Vec<SecretDelivery>) -> TaskLaunchSpec {
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.secrets = secrets
            .into_iter()
            .enumerate()
            .map(|(index, delivery)| {
                SecretReference::new(format!("secret-{index}"), "gh", "key", delivery)
            })
            .collect();
        TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({}),
            workspace,
            environment,
            ResourceProfile::new(1000, 2048),
        )
    }

    fn server(dir: &Dir, extra: &[&str]) -> UntrustedServer {
        let extra: Vec<String> = extra.iter().map(|name| name.to_string()).collect();
        UntrustedServer::new(&dir.0.join("storage"), &extra, AddressMode::Trust).unwrap()
    }

    fn approvals(dir: &Dir) -> AddressApprovals {
        AddressApprovals::of(&ControllerStatePaths::new(dir.0.join("state")))
    }

    /// A controller in the `approve` mode over `dir`; a new one over the
    /// same directory is a restarted controller.
    fn approving(dir: &Dir) -> UntrustedServer {
        UntrustedServer::new(
            &dir.0.join("storage"),
            &[],
            AddressMode::Approve(approvals(dir)),
        )
        .unwrap()
    }

    /// A launch spec cloning `remote`.
    pub(in crate::local) fn git_spec(remote: &str) -> TaskLaunchSpec {
        spec(git(remote), vec![])
    }

    fn waits(decision: &PreLaunch) -> bool {
        matches!(decision, PreLaunch::Wait { .. })
    }

    /// Covers AE5, AE6 and R15: a new address waits and is pending; once
    /// approved it passes, also after a restart; another address, or the
    /// same one written differently, waits; a withdrawn one waits again.
    #[test]
    fn an_address_is_cloned_only_once_it_is_approved_as_written() {
        let dir = Dir::new();
        let a = "https://git.example.com/a.git";

        let first = approving(&dir).addresses(&git_spec(a));
        let PreLaunch::Wait { detail } = &first else {
            panic!("{first:?}");
        };
        assert!(
            detail.contains(a) && detail.contains("controller's computer"),
            "{detail}"
        );
        let pending = approvals(&dir).list().unwrap().pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].address, a);

        approvals(&dir).approve(a).unwrap();
        assert_eq!(approving(&dir).addresses(&git_spec(a)), PreLaunch::Proceed);
        assert_eq!(
            approving(&dir).addresses(&git_spec(a)),
            PreLaunch::Proceed,
            "a later launch, after a restart, passes without waiting"
        );
        for other in [
            "https://git.example.com/b.git",
            "https://git.example.com/a.git/",
            "ssh://git.example.com/a.git",
        ] {
            assert!(
                waits(&approving(&dir).addresses(&git_spec(other))),
                "{other}"
            );
        }
        assert!(matches!(
            approving(&dir).addresses(&git_spec("HTTPS://git.example.com/a.git")),
            PreLaunch::Refuse { .. }
        ));

        approvals(&dir).withdraw(a).unwrap();
        assert!(waits(&approving(&dir).addresses(&git_spec(a))));
    }

    #[test]
    fn every_unapproved_address_of_a_task_is_named_and_recorded_together() {
        let dir = Dir::new();
        let mut workspace = git("https://git.example.com/a.git");
        workspace
            .repositories
            .extend(git("git@git.internal:team/b.git").repositories);

        let decision = approving(&dir).addresses(&spec(workspace, vec![]));

        let PreLaunch::Wait { detail } = decision else {
            panic!("{decision:?}");
        };
        assert!(
            detail.contains("a.git") && detail.contains("team/b.git"),
            "{detail}"
        );
        assert_eq!(approvals(&dir).list().unwrap().pending.len(), 2);
    }

    #[test]
    fn a_published_image_that_copies_host_files_into_home_is_refused() {
        use narsor_model::domain::HomeSource;
        let dir = Dir::new();
        let with_home = |home: Vec<HomeSource>| {
            let mut spec = git_spec("https://git.example.com/a.git");
            let component = PinnedImageComponent {
                name: "glab".into(),
                version: None,
                home,
            };
            let environment = spec.pinned_environment().unwrap().clone();
            spec = spec.with_environment(environment.with_image_components(vec![component]));
            server(&dir, &[]).check(&spec)
        };

        assert_eq!(with_home(Vec::new()), Ok(()));
        let refused = with_home(vec![HomeSource {
            from: "~/.ssh".into(),
            to: ".ssh".into(),
        }])
        .unwrap_err();
        assert!(
            refused.contains("'glab'") && refused.contains("host files"),
            "{refused}"
        );
    }

    #[test]
    fn an_https_address_with_user_information_is_refused_without_showing_it() {
        let dir = Dir::new();
        for remote in [
            "https://u:secret@git.example.com/a.git",
            "https://secret@git.example.com/a.git",
            "https://github.com@evil.example/a.git",
        ] {
            let decision = approving(&dir).addresses(&git_spec(remote));
            let PreLaunch::Refuse { reason } = decision else {
                panic!("{remote}: {decision:?}");
            };
            assert!(
                !reason.contains("secret") && !reason.contains("github.com@"),
                "{reason}"
            );
        }
        assert!(
            approvals(&dir).list().unwrap().pending.is_empty(),
            "nothing that could hold a credential is stored"
        );
    }

    /// Covers AE7: the `trust` mode clones any address the shared policy
    /// accepts, and records nothing; it turns off none of the other checks.
    #[test]
    fn the_trust_mode_lifts_only_the_address_approval() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        assert_eq!(
            server.addresses(&git_spec("ssh://git@10.0.0.5:2222/team/app.git")),
            PreLaunch::Proceed
        );
        assert!(matches!(
            server.addresses(&git_spec("file:///home/me/repo")),
            PreLaunch::Refuse { .. }
        ));
        assert!(!approvals(&dir).file().exists());
        assert!(server
            .check(&spec(
                TaskWorkspace::none(),
                vec![SecretDelivery::Env("LD_PRELOAD".into())]
            ))
            .is_err());
        assert!(server.check(&spec(local("/etc".into()), vec![])).is_err());
    }

    #[test]
    fn a_workspace_outside_the_storage_is_refused() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        let inside = dir.0.join("storage/project");
        std::fs::create_dir_all(&inside).unwrap();
        std::os::unix::fs::symlink("/etc", dir.0.join("storage/etc")).unwrap();
        assert!(server
            .check(&spec(local(inside.display().to_string()), vec![]))
            .is_ok());
        for path in [
            dir.0.join("storage/../outside").display().to_string(),
            dir.0.join("storage/project/../../").display().to_string(),
            dir.0.join("storage/etc").display().to_string(),
            "/etc".to_string(),
            "relative".to_string(),
        ] {
            let error = server
                .check(&spec(local(path.clone()), vec![]))
                .expect_err(&path);
            assert!(
                error.contains("storage") || error.contains("exist"),
                "the refusal says the path is outside the storage or missing"
            );
        }
        assert!(server.check(&spec(TaskWorkspace::none(), vec![])).is_ok());
    }

    fn local(path: String) -> TaskWorkspace {
        TaskWorkspace::single(TaskRepository::new(
            "project",
            TaskRepositorySource::Local { path },
        ))
    }

    fn git(remote_url: &str) -> TaskWorkspace {
        TaskWorkspace::single(TaskRepository::new(
            "project",
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: None,
                remote_url: remote_url.to_string(),
                commit: String::new(),
                git_ref: None,
                ref_origin: None,
                credential: None,
            })),
        ))
    }

    #[test]
    fn a_git_workspace_is_cloned_over_https_or_ssh_only() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        for remote in [
            "https://github.com/acme/app.git",
            "https://10.1.2.3/acme/app.git",
            "ssh://git@git.internal:2222/acme/app.git",
            "git@github.com:acme/private.git",
        ] {
            assert!(server.check(&spec(git(remote), vec![])).is_ok(), "{remote}");
        }
        for remote in [
            "/home/me/secret-repo",
            "../secret-repo",
            "file:///home/me/secret-repo",
            "http://github.com/acme/app.git",
            "ext::sh -c touch% /tmp/pwned",
            "HTTPS://github.com/acme/app.git",
            " https://github.com/acme/app.git",
            "ssh://-oProxyCommand=touch/acme/app.git",
        ] {
            let error = server.check(&spec(git(remote), vec![])).expect_err(remote);
            assert!(error.contains("https://"), "the refusal names https://");
        }
    }

    #[test]
    fn every_repository_of_a_workspace_is_checked() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        let mut workspace = git("https://github.com/acme/app.git");
        workspace
            .repositories
            .extend(git("/home/me/secret-repo").repositories);
        let error = server.check(&spec(workspace, vec![])).unwrap_err();
        assert!(error.contains("https://"), "the refusal names https://");
    }

    #[test]
    fn a_refusal_does_not_show_the_remotes_credentials() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        for remote in [
            "http://user:s3cret@github.com/acme/app.git",
            "ssh://user:s3cret@github.com/acme/app.git",
            "file://user:s3cret@github.com/acme/app.git",
        ] {
            let error = server.check(&spec(git(remote), vec![])).expect_err(remote);
            assert!(
                !error.contains("s3cret"),
                "the refusal never echoes the password"
            );
        }
    }

    #[test]
    fn a_secret_goes_only_into_an_allowed_variable() {
        let dir = Dir::new();
        for name in ["LD_PRELOAD", "PATH", "NARSOR_X"] {
            let error = server(&dir, &[])
                .check(&spec(
                    TaskWorkspace::none(),
                    vec![SecretDelivery::Env(name.into())],
                ))
                .expect_err(name);
            assert!(
                error.contains("--allow-env"),
                "the refusal names --allow-env"
            );
        }
        for name in ALLOWED_SECRET_ENVS {
            assert!(server(&dir, &[])
                .check(&spec(
                    TaskWorkspace::none(),
                    vec![SecretDelivery::Env(name.into())]
                ))
                .is_ok());
        }
        assert!(server(&dir, &["MY_TOOL_TOKEN"])
            .check(&spec(
                TaskWorkspace::none(),
                vec![SecretDelivery::Env("MY_TOOL_TOKEN".into())]
            ))
            .is_ok());
    }

    #[test]
    fn a_secret_file_stays_inside_the_private_home() {
        let dir = Dir::new();
        for path in [
            "../../.ssh/authorized_keys",
            "/home/me/.ssh/authorized_keys",
        ] {
            assert!(
                server(&dir, &[])
                    .check(&spec(
                        TaskWorkspace::none(),
                        vec![SecretDelivery::File(path.into())]
                    ))
                    .is_err(),
                "{path}"
            );
        }
        assert!(server(&dir, &[])
            .check(&spec(
                TaskWorkspace::none(),
                vec![SecretDelivery::File(".config/gh/hosts.yml".into())]
            ))
            .is_ok());
    }

    #[test]
    fn the_task_image_follows_the_rules_of_the_environments_secrets() {
        use narsor_model::domain::{
            ComponentSecret, HomeSource, ImageSpec, TaskImage, TaskImageComponent,
        };
        let dir = Dir::new();
        let image = |secret: Option<SecretDelivery>, home_to: &str| TaskImage {
            base: ImageSpec::pinned("debian:trixie-slim"),
            components: vec![TaskImageComponent {
                name: "glab".into(),
                install: Some("true\n".into()),
                version: None,
                secrets: secret
                    .map(|delivery| ComponentSecret {
                        name: "gitlab-token".into(),
                        delivery,
                    })
                    .into_iter()
                    .collect(),
                home: vec![HomeSource {
                    from: "~/.config/glab-cli".into(),
                    to: home_to.into(),
                }],
            }],
            secrets: Vec::new(),
        };
        let check = |image: TaskImage| {
            let mut spec = spec(TaskWorkspace::none(), vec![]);
            let mut environment = spec.environment.take().unwrap();
            environment.task_image = Some(image);
            server(&dir, &[]).check(&spec.with_environment(environment.sealed()))
        };

        assert!(check(image(
            Some(SecretDelivery::Env("GH_TOKEN".into())),
            ".config/glab-cli"
        ))
        .is_ok());
        for (case, image, expected) in [
            (
                "a component secret in a variable not allowed",
                image(
                    Some(SecretDelivery::Env("LD_PRELOAD".into())),
                    ".config/glab-cli",
                ),
                "--allow-env",
            ),
            (
                "a component secret file outside the HOME",
                image(
                    Some(SecretDelivery::File("../.ssh/id_ed25519".into())),
                    ".config/glab-cli",
                ),
                "relative path",
            ),
            (
                "a home copy outside the HOME",
                image(None, "../../.ssh/authorized_keys"),
                "relative path",
            ),
            (
                "an absolute home target",
                image(None, "/etc/profile.d/x.sh"),
                "relative path",
            ),
        ] {
            let error = check(image).expect_err(case);
            assert!(
                error.contains(expected),
                "{case}: the refusal names {expected}"
            );
        }
    }

    #[test]
    fn a_launch_spec_with_an_unknown_field_is_refused() {
        use narsor_protocol::launch::LaunchSpecEnvelope;
        let mut value = serde_json::to_value(spec(TaskWorkspace::none(), vec![])).unwrap();
        assert!(serde_json::from_value::<LaunchSpecEnvelope>(value.clone()).is_ok());
        value
            .as_object_mut()
            .unwrap()
            .insert("program".into(), serde_json::json!("/bin/sh"));
        assert!(serde_json::from_value::<LaunchSpecEnvelope>(value).is_err());
    }
}
