//! Handing mounted credentials to the tools that need them (R19).
//!
//! The backend mounts every credential of a task read-only, one file per
//! secret reference *name*, in a directory outside task storage (for
//! Kubernetes, a projected secret volume). The runner never copies a value
//! anywhere: not into the workspace, the Engine state, the private HOME or a
//! log. It only makes each value reachable the way its tool expects
//! ([`SecretDelivery`]):
//!
//! * **`env`** — the value becomes an environment variable of the runner
//!   process, which every action's child process inherits. This is the one
//!   place a value leaves its file, because that is what the tool asked for;
//!   [`ProcessEnvironment`] hands it to the caller that owns the process
//!   environment (the CLI entry point) rather than setting it from library
//!   code.
//! * **`file`** — a symbolic link at the requested path below the private
//!   HOME points at the mounted file. The link lives on task storage; the
//!   value does not. A link left by an earlier incarnation is replaced, so a
//!   remounted secret is always the one used. A runner that keeps the host's
//!   HOME ([`super::HomeMode::Host`]) refuses it rather than write a link
//!   into a HOME that is not the task's.
//!
//! A backend may also grant secrets the task's environment does not name
//! ([`SecretGrant`], `--deliver-secret`): the runner delivers them the same
//! way and does not need to know why the backend granted them.
//!
//! The Git clone credential (R39) is used the same way: by path, through a
//! credential helper that reads the file itself
//! ([`crate::workspace::clone_pinned_commit`]).

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::domain::{ResolvedEnvironment, SecretDelivery, SecretReference, SecretValue};

use super::home::API_KEY_ENVS;
use super::RunnerError;

/// Environment a runner process must set before it starts any work.
#[derive(Debug, Default)]
pub struct ProcessEnvironment {
    /// The private HOME on task storage (R17), or `None` to keep the HOME
    /// the runner was started with.
    pub home: Option<PathBuf>,
    /// `env`-delivered secrets, by variable name.
    pub secrets: Vec<(String, SecretValue)>,
    /// Plain variables the runner adds itself (where the task finds its
    /// materials and leaves documents for its owner, U9).
    pub task: Vec<(String, String)>,
}

impl ProcessEnvironment {
    /// Every variable to set, the secrets last.
    pub fn variables(&self) -> impl Iterator<Item = (&str, &str)> {
        self.home
            .iter()
            .map(|home| ("HOME", home.to_str().unwrap_or_default()))
            .chain(
                self.task
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
            )
            .chain(
                self.secrets
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.expose())),
            )
    }

    /// Every inherited variable to drop before any work: the API keys that
    /// would turn a subscription login into API billing, unless the task was
    /// given that key as a secret.
    pub fn removed(&self) -> impl Iterator<Item = &'static str> + '_ {
        API_KEY_ENVS
            .into_iter()
            .filter(|name| self.secrets.iter().all(|(secret, _)| secret != name))
    }
}

/// A mounted secret the backend asks the runner to deliver beside the ones
/// the task's environment names (`--deliver-secret`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretGrant {
    /// The file name in the secrets directory.
    pub name: String,
    /// How its tool expects it.
    pub delivery: SecretDelivery,
}

impl FromStr for SecretGrant {
    type Err = String;

    /// Parses `<name>=env:<VARIABLE>` or `<name>=file:<path relative to
    /// HOME>`. The name is before the first `=`, so a path may hold one.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let malformed = || format!("'{value}' is not <name>=env:<VARIABLE> or <name>=file:<path>");
        let (name, delivery) = value.split_once('=').ok_or_else(malformed)?;
        let delivery = match delivery.split_once(':') {
            Some(("env", variable)) => SecretDelivery::Env(variable.to_string()),
            Some(("file", path)) => SecretDelivery::File(path.to_string()),
            _ => return Err(malformed()),
        };
        if !is_plain_name(name) {
            return Err(format!(
                "'{value}': the secret name must be one plain path component"
            ));
        }
        if let Some(problem) = delivery.problem() {
            return Err(format!("'{value}': {problem}"));
        }
        Ok(Self {
            name: name.to_string(),
            delivery,
        })
    }
}

/// The mounted secrets of a task.
#[derive(Debug, Clone)]
pub struct MountedSecrets {
    dir: Option<PathBuf>,
    grants: Vec<SecretGrant>,
}

impl MountedSecrets {
    /// Secrets mounted under `dir`, or none at all.
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            grants: Vec::new(),
        }
    }

    /// Also delivers `grants`, the secrets the backend names itself.
    pub fn with_grants(mut self, grants: Vec<SecretGrant>) -> Self {
        self.grants = grants;
        self
    }

    /// The mounted file of `reference`, checked to exist.
    pub fn file(&self, reference: &SecretReference) -> Result<PathBuf, RunnerError> {
        self.named_file(&reference.name)
    }

    /// The mounted file of the secret `name`, checked to exist.
    fn named_file(&self, name: &str) -> Result<PathBuf, RunnerError> {
        let missing = |detail: String| RunnerError::Secret {
            name: name.to_string(),
            detail,
        };
        if !is_plain_name(name) {
            return Err(missing(
                "a secret reference name must be one plain path component".to_string(),
            ));
        }
        let Some(dir) = &self.dir else {
            return Err(missing(
                "no secrets directory was mounted (--secrets-dir)".to_string(),
            ));
        };
        let path = dir.join(name);
        if !path.is_file() {
            return Err(missing(format!("'{}' is not mounted", path.display())));
        }
        Ok(path)
    }

    /// Makes every secret of `environment`, and every granted one, reachable
    /// for its tool, below the private `home` (`None` keeps the host's
    /// HOME), and returns what the process environment must hold.
    ///
    /// Fails before any work when a referenced secret is not mounted: a
    /// tool that finds no credential half-way through a task is a worse
    /// failure than a task that never starts.
    pub fn materialize(
        &self,
        environment: &ResolvedEnvironment,
        home: Option<&Path>,
    ) -> Result<ProcessEnvironment, RunnerError> {
        let references = environment.secrets.iter().map(|reference| {
            (
                reference.name.as_str(),
                &reference.delivery,
                Some(reference.key.as_str()),
            )
        });
        let grants = self
            .grants
            .iter()
            .map(|grant| (grant.name.as_str(), &grant.delivery, None));
        self.materialize_named(references.chain(grants), home)
    }

    fn materialize_named<'a>(
        &self,
        references: impl IntoIterator<Item = (&'a str, &'a SecretDelivery, Option<&'a str>)>,
        home: Option<&Path>,
    ) -> Result<ProcessEnvironment, RunnerError> {
        let mut process = ProcessEnvironment {
            home: home.map(Path::to_path_buf),
            secrets: Vec::new(),
            task: Vec::new(),
        };
        for (name, delivery, key) in references {
            if let Some(problem) = delivery.problem() {
                return Err(RunnerError::Secret {
                    name: name.to_string(),
                    detail: problem,
                });
            }
            let file = self
                .named_file(name)
                .map_err(|error| in_secret(error, key))?;
            match delivery {
                SecretDelivery::Env(name) => {
                    let value = fs::read_to_string(&file)
                        .map_err(|source| RunnerError::io(&file, source))?;
                    let value = value.strip_suffix('\n').unwrap_or(&value).to_string();
                    process
                        .secrets
                        .push((name.clone(), SecretValue::new(value)));
                }
                SecretDelivery::File(relative) => match home {
                    Some(home) => link_into_home(home, relative, &file)?,
                    None => {
                        return Err(RunnerError::Secret {
                            name: name.to_string(),
                            detail: "file delivery needs the private HOME (--home private)"
                                .to_string(),
                        })
                    }
                },
            }
        }
        Ok(process)
    }
}

/// `error` with where the controller takes the secret from, when its key
/// names one key of a Kubernetes Secret (`secret-name/key`): the operator
/// adds that key.
fn in_secret(error: RunnerError, key: Option<&str>) -> RunnerError {
    match (error, key.and_then(|key| key.split_once('/'))) {
        (RunnerError::Secret { name, detail }, Some((secret, key))) => RunnerError::Secret {
            name,
            detail: format!("{detail}: add the key '{key}' to the Secret '{secret}'"),
        },
        (error, _) => error,
    }
}

/// Points `{home}/{relative}` at the mounted `target`.
fn link_into_home(home: &Path, relative: &str, target: &Path) -> Result<(), RunnerError> {
    let link = home.join(relative);
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|source| RunnerError::io(parent, source))?;
    }
    match fs::symlink_metadata(&link) {
        Ok(metadata) if metadata.is_dir() => {
            return Err(RunnerError::Secret {
                name: relative.to_string(),
                detail: format!("'{}' is a directory in the private HOME", link.display()),
            })
        }
        // A link of an earlier incarnation, or a file a tool wrote over the
        // path reserved for the credential: either way the mounted secret
        // is what belongs there now.
        Ok(_) => fs::remove_file(&link).map_err(|source| RunnerError::io(&link, source))?,
        Err(_) => {}
    }
    std::os::unix::fs::symlink(target, &link).map_err(|source| RunnerError::io(&link, source))
}

fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\0')
        && name.len() <= 255
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(name: &str, delivery: SecretDelivery) -> SecretReference {
        SecretReference::new(name, "tool", format!("secret/{name}"), delivery)
    }

    /// A secrets directory that deletes itself.
    struct Mounted(PathBuf);

    impl Drop for Mounted {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mounted(values: &[(&str, &str)]) -> (Mounted, MountedSecrets) {
        let dir = std::env::temp_dir().join(format!("narsor-secrets-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        for (name, value) in values {
            fs::write(dir.join(name), value).unwrap();
        }
        let secrets = MountedSecrets::new(Some(dir.clone()));
        (Mounted(dir), secrets)
    }

    #[test]
    fn a_host_home_leaves_home_alone() {
        let process = ProcessEnvironment {
            home: None,
            ..Default::default()
        };
        assert!(process.variables().all(|(name, _)| name != "HOME"));

        let private = ProcessEnvironment {
            home: Some(PathBuf::from("/storage/home")),
            ..Default::default()
        };
        assert!(private
            .variables()
            .any(|(name, value)| name == "HOME" && value == "/storage/home"));
    }

    #[test]
    fn inherited_api_keys_are_removed_unless_the_task_was_given_one() {
        let process = ProcessEnvironment {
            secrets: vec![("OPENAI_API_KEY".into(), SecretValue::new("sk"))],
            ..Default::default()
        };
        let removed: Vec<&str> = process.removed().collect();
        assert_eq!(removed, vec!["ANTHROPIC_API_KEY", "CODEX_API_KEY"]);
    }

    #[test]
    fn a_file_secret_is_refused_without_a_private_home() {
        let (_dir, secrets) = mounted(&[("gh", "token")]);
        let mut environment = ResolvedEnvironment::harness_only("codex");
        environment.secrets = vec![reference(
            "gh",
            SecretDelivery::File(".config/gh/hosts.yml".into()),
        )];
        let error = secrets.materialize(&environment, None).unwrap_err();
        assert!(
            error.to_string().contains("private HOME"),
            "the refusal says a private HOME is needed"
        );
    }

    #[test]
    fn an_env_secret_is_delivered_with_a_host_home() {
        let (_dir, secrets) = mounted(&[("key", "sk-1\n")]);
        let mut environment = ResolvedEnvironment::harness_only("codex");
        environment.secrets = vec![reference(
            "key",
            SecretDelivery::Env("CODEX_API_KEY".into()),
        )];
        let process = secrets.materialize(&environment, None).unwrap();
        assert_eq!(process.home, None);
        assert!(process
            .variables()
            .any(|(name, value)| name == "CODEX_API_KEY" && value == "sk-1"));
    }

    /// A backend grants secrets the environment does not name; the runner
    /// delivers them like the environment's and refuses a grant that is not
    /// mounted.
    #[test]
    fn granted_secrets_are_delivered_like_the_environments() {
        let (_dir, secrets) = mounted(&[("gitlab-token", "glpat-1\n")]);
        let environment = ResolvedEnvironment::harness_only("claude-code");
        let grants = vec!["gitlab-token=env:GITLAB_TOKEN".parse().unwrap()];

        let process = secrets
            .with_grants(grants.clone())
            .materialize(&environment, None)
            .unwrap();
        assert!(process
            .variables()
            .any(|(name, value)| name == "GITLAB_TOKEN" && value == "glpat-1"));

        let (_empty, none_mounted) = mounted(&[]);
        let error = none_mounted
            .with_grants(grants)
            .materialize(&environment, None)
            .unwrap_err();
        assert!(
            error.to_string().contains("gitlab-token"),
            "the refusal names gitlab-token"
        );
    }

    #[test]
    fn a_grant_is_parsed_or_refused_with_its_text() {
        let file: SecretGrant = "gh-hosts=file:.config/gh/hosts.yml".parse().unwrap();
        assert_eq!(
            file.delivery,
            SecretDelivery::File(".config/gh/hosts.yml".into())
        );
        for refused in [
            "token",
            "token=GH_TOKEN",
            "../x=env:A",
            "t=env:HOME",
            "t=file:/etc/x",
        ] {
            let error = refused.parse::<SecretGrant>().unwrap_err();
            assert!(error.contains(refused), "{refused}: {error}");
        }
    }

    /// R19: an `env` secret becomes the tool's variable and a `file` secret
    /// a link below the private HOME to the mount; neither value is written
    /// anywhere on the task storage.
    #[test]
    fn secrets_reach_their_tools_without_being_copied_onto_task_storage() {
        let (_dir, secrets) = mounted(&[
            ("github-token", "tok-123-secret\n"),
            ("gh-hosts", "hosts-secret-xyz"),
        ]);
        let storage =
            Mounted(std::env::temp_dir().join(format!("narsor-storage-{}", uuid::Uuid::new_v4())));
        let home = storage.0.join("home");
        fs::create_dir_all(&home).unwrap();
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.secrets = vec![
            reference("github-token", SecretDelivery::Env("GH_TOKEN".into())),
            reference(
                "gh-hosts",
                SecretDelivery::File(".config/gh/hosts.yml".into()),
            ),
        ];

        let process = secrets.materialize(&environment, Some(&home)).unwrap();

        assert!(process
            .variables()
            .any(|(name, value)| name == "GH_TOKEN" && value == "tok-123-secret"));
        let link = home.join(".config/gh/hosts.yml");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&link).unwrap(), "hosts-secret-xyz");
        let mut stack = vec![storage.0.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    stack.push(entry.path());
                } else if kind.is_file() {
                    let text = fs::read_to_string(entry.path()).unwrap_or_default();
                    assert!(
                        !text.contains("tok-123-secret") && !text.contains("hosts-secret-xyz"),
                        "a secret leaked into {}",
                        entry.path().display()
                    );
                }
            }
        }
    }
}
