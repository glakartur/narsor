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
//! * a Git workspace is cloned over `https://` only — never a path or a
//!   `file://`, `ssh://` or `git@host:` remote, which would clone a
//!   repository of the user's disk or one their SSH keys open; the runner
//!   is also started so that the clone uses none of the user's own git
//!   configuration and credentials, only the pinned one; nor may it name
//!   this machine or an address of a private network, which the server
//!   could probe through git's errors;
//! * a secret goes only into an environment variable a harness or tool the
//!   runner supports reads ([`ALLOWED_SECRET_ENVS`]), or one the user allowed
//!   with `--allow-env` — never `PATH`, `LD_PRELOAD` or the like;
//! * a secret file must be a relative path without `..`, inside the private
//!   HOME (the runner refuses the others too);
//! * the same holds for the task image: its secrets and those of its
//!   components, and the HOME target of every component's `home` copy.
//!
//! The runner program is fixed (`narsor-runner` beside the controller) and
//! the spec has no unknown fields (the runner reads it with
//! `deny_unknown_fields`). None of this keeps a task's own code — what a
//! harness runs — from reading the user's files: a task runs as the user,
//! without a container.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use narsor_model::domain::{GitIdentity, SecretDelivery, TaskLaunchSpec, TaskRepositorySource};
use narsor_shared::git::{check_https_remote, RemoteWording};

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

/// The checks for one controller's storage and allowed variables.
#[derive(Debug, Clone)]
pub struct UntrustedServer {
    storage: PathBuf,
    allowed_envs: BTreeSet<String>,
}

impl UntrustedServer {
    /// Checks against `storage` (which must exist) and the built-in
    /// variables plus `extra_envs`.
    pub fn new(storage: &Path, extra_envs: &[String]) -> std::io::Result<Self> {
        Ok(Self {
            storage: storage.canonicalize()?,
            allowed_envs: ALLOWED_SECRET_ENVS
                .iter()
                .map(|name| name.to_string())
                .chain(extra_envs.iter().cloned())
                .collect(),
        })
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

/// Refuses a Git remote other than an `https://` URL naming a host beyond
/// this machine and its private network.
fn check_remote(identity: &GitIdentity) -> Result<(), String> {
    check_https_remote(&identity.remote_url, &RemoteWording::UNTRUSTED_SERVER)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        UntrustedServer::new(&dir.0.join("storage"), &extra).unwrap()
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
    fn a_git_workspace_is_cloned_over_https_only() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        assert!(server
            .check(&spec(git("https://github.com/acme/app.git"), vec![]))
            .is_ok());
        for remote in [
            "/home/me/secret-repo",
            "../secret-repo",
            "file:///home/me/secret-repo",
            "ssh://git@github.com/acme/private.git",
            "git@github.com:acme/private.git",
            "http://github.com/acme/app.git",
            "ext::sh -c touch% /tmp/pwned",
            "https:github.com/acme/app.git",
            "https:/github.com/acme/app.git",
            "HTTPS://github.com/acme/app.git",
            " https://github.com/acme/app.git",
            "https://github.com\\@evil.example/app.git",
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
    fn a_git_workspace_on_this_machine_or_its_network_is_refused() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        for remote in [
            "https://localhost/acme/app.git",
            "https://git.localhost./acme/app.git",
            "https://127.0.0.1:8443/acme/app.git",
            "https://2130706433/acme/app.git",
            "https://10.1.2.3/acme/app.git",
            "https://172.16.0.1/acme/app.git",
            "https://192.168.1.10/acme/app.git",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/acme/app.git",
            "https://0.0.0.0/acme/app.git",
            "https://[::1]/acme/app.git",
            "https://[fd00::1]/acme/app.git",
            "https://[fe80::1]/acme/app.git",
            "https://[::ffff:10.0.0.1]/acme/app.git",
        ] {
            let error = server.check(&spec(git(remote), vec![])).expect_err(remote);
            assert!(
                error.contains("private network"),
                "the refusal names the private network"
            );
        }
        assert!(server
            .check(&spec(git("https://140.82.112.3/acme/app.git"), vec![]))
            .is_ok());
    }

    #[test]
    fn a_refusal_does_not_show_the_remotes_credentials() {
        let dir = Dir::new();
        let server = server(&dir, &[]);
        for remote in [
            "http://user:s3cret@github.com/acme/app.git",
            "https://user:s3cret@10.0.0.1/acme/app.git",
            "https:user:s3cret@github.com/acme/app.git",
            "user:s3cret@github.com:acme/app.git",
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
                install: "true\n".into(),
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
