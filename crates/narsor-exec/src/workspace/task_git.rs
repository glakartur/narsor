//! The git access a task keeps to its own repositories.
//!
//! A repository with a `git_credential` is cloned with a one-shot helper
//! ([`super::git_secret`]). After the clone, the task's own git commands
//! (an agent's `git fetch` or `git push`) need the same secret. The runner
//! writes it into the repository's local configuration at every start, as
//! paths only, so a secret mounted at another path, or a new value of it,
//! is simply used:
//!
//! | Secret kind | Local configuration |
//! | --- | --- |
//! | token, user name and password | `credential.<scheme>://<host>[:<port>].helper`: first empty (drops every helper configured before it for that host), then a helper that reads the mounted file |
//! | SSH key | `core.sshCommand`: copies the mounted key for one `ssh` run into a private folder below a base the runner chose, then runs `ssh -F <repository ssh config>`; and `ssh.variant=ssh` |
//!
//! Both answer for the repository's host only. Another host gets the
//! user's own setup and nothing of the repository's secret.
//!
//! The repository's ssh config holds, in this order, a `Host <host>` block
//! with the key copy (`IdentityFile ${NARSOR_GIT_KEY}`) and, when the
//! controller recorded host keys, the strict known-hosts options; then
//! `Match all` and `Include ~/.ssh/config`. `ssh` keeps the first value it
//! reads, so the user's own `Host *` rules cannot weaken the repository's
//! host. `IdentityFile` with an environment variable needs OpenSSH 8.4.
//!
//! None of this is a security boundary: the task runs as the user that owns
//! the files and can read the mounted secret. The limit of what it may do
//! is the scope of the secret on the git host.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use narsor_shared::git::RemoteKind;

use super::git_secret::{credential_helper, shell_quoted, GitSecretError, GitSecretKind};
use super::git_ssh::KnownHostsMode;

/// The environment variable that names the key copy of one `ssh` run, read
/// by the repository's ssh config.
const KEY_ENV: &str = "NARSOR_GIT_KEY";

/// Where the SSH files of a repository's git access live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshFiles {
    /// The repository's ssh config, written by [`TaskGitWriter::write`].
    pub config: PathBuf,
    /// The folder below which each `ssh` run makes its private key copy.
    /// Never on task storage, and never the caller's `TMPDIR`.
    pub temp_base: PathBuf,
    /// The host keys the controller recorded, when it did.
    pub known_hosts: Option<KnownHostsMode>,
}

/// The local git configuration that gives a repository its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGitConfig {
    /// `(key, value)` pairs, added in this order. A key that appears here
    /// has all its earlier values removed first.
    pub entries: Vec<(String, String)>,
    /// The repository's ssh config: its path and its text.
    pub ssh_config: Option<(PathBuf, String)>,
}

impl TaskGitConfig {
    /// The keys this configuration owns, each once, in order.
    pub fn keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = Vec::new();
        for (key, _) in &self.entries {
            if !keys.contains(&key.as_str()) {
                keys.push(key);
            }
        }
        keys
    }
}

/// The local git configuration for the secret in `secret_file` of `kind`
/// (already checked to fit `remote_kind`) of the repository at `remote`.
/// `ssh` is used for an SSH key only.
pub fn task_git_config(
    remote: &str,
    remote_kind: &RemoteKind,
    kind: GitSecretKind,
    secret_file: &Path,
    ssh: &SshFiles,
) -> Result<TaskGitConfig, GitSecretError> {
    kind.check_fits(remote_kind)?;
    match (remote_kind, credential_helper(kind, secret_file)?) {
        (RemoteKind::Https, Some(helper)) => {
            let key = format!("credential.{}.helper", https_host_url(remote)?);
            Ok(TaskGitConfig {
                entries: vec![(key.clone(), String::new()), (key, helper)],
                ssh_config: None,
            })
        }
        (RemoteKind::Ssh { host, .. }, None) => Ok(TaskGitConfig {
            entries: vec![
                (
                    "core.sshCommand".to_string(),
                    ssh_command(secret_file, ssh)?,
                ),
                ("ssh.variant".to_string(), "ssh".to_string()),
            ],
            ssh_config: Some((ssh.config.clone(), ssh_config(host, ssh)?)),
        }),
        // `check_fits` lets no other pair through.
        _ => Err(GitSecretError::KindMismatch {
            kind,
            remote: "this remote",
        }),
    }
}

/// `scheme://host[:port]` of an `https` remote: no user, no path.
fn https_host_url(remote: &str) -> Result<String, GitSecretError> {
    let unusable = || GitSecretError::KindMismatch {
        kind: GitSecretKind::Token,
        remote: "a remote without a host",
    };
    let url = reqwest::Url::parse(remote).map_err(|_| unusable())?;
    let host = url.host_str().ok_or_else(unusable)?;
    Ok(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// The `core.sshCommand`: a shell function that copies the key for one
/// `ssh` run, as `ssh` wants it (`0600`, line ends without `\r`, a final
/// line end), and removes the copy when the run ends.
fn ssh_command(key: &Path, ssh: &SshFiles) -> Result<String, GitSecretError> {
    let base = shell_quoted(&ssh.temp_base.join("narsor-ssh.XXXXXX"))?;
    let key = shell_quoted(key)?;
    let config = shell_quoted(&ssh.config)?;
    Ok(format!(
        "f() {{ d=$(mktemp -d {base}) || exit 1; trap 'rm -rf \"$d\"' EXIT; \
         (umask 077 && awk '{{ sub(/\\r$/, \"\"); print }}' {key} > \"$d/id\") || exit 1; \
         {KEY_ENV}=\"$d/id\" ssh -F {config} \"$@\"; }}; f"
    ))
}

/// The repository's ssh config; see the module text for its order.
fn ssh_config(host: &str, ssh: &SshFiles) -> Result<String, GitSecretError> {
    let mut lines = vec![
        format!("Host {host}"),
        format!("  IdentityFile ${{{KEY_ENV}}}"),
        "  IdentitiesOnly yes".to_string(),
    ];
    if let Some(mode) = &ssh.known_hosts {
        lines.push(format!(
            "  UserKnownHostsFile {}",
            config_quoted(mode.file())?
        ));
        lines.push("  GlobalKnownHostsFile /dev/null".to_string());
        lines.push("  HashKnownHosts no".to_string());
        lines.push(format!(
            "  StrictHostKeyChecking {}",
            mode.strict_checking()
        ));
    }
    lines.push("Match all".to_string());
    lines.push("Include ~/.ssh/config".to_string());
    let mut text = lines.join("\n");
    text.push('\n');
    Ok(text)
}

/// `path` in double quotes for an ssh config, or a refusal when it holds a
/// quote or a newline.
fn config_quoted(path: &Path) -> Result<String, GitSecretError> {
    let text = path.to_string_lossy();
    if text.contains('"') {
        return Err(GitSecretError::UnsafePath {
            path: path.to_path_buf(),
        });
    }
    // Refuses a single quote or a newline the same way.
    shell_quoted(path)?;
    Ok(format!("\"{text}\""))
}

/// Writes a [`TaskGitConfig`] into a repository.
pub trait TaskGitWriter: Send + Sync {
    /// Writes the ssh config, then replaces the keys of `config` in the
    /// local configuration of the repository at `repository`: their old
    /// values are removed, the new ones added in order.
    fn write(&self, repository: &Path, config: &TaskGitConfig) -> io::Result<()>;
}

/// [`TaskGitWriter`] with `git config --file <repository>/.git/config`,
/// which reads no other configuration and runs nothing of the repository.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitConfigFile;

impl TaskGitWriter for GitConfigFile {
    fn write(&self, repository: &Path, config: &TaskGitConfig) -> io::Result<()> {
        if let Some((path, text)) = &config.ssh_config {
            write_private(path, text)?;
        }
        let file = repository.join(".git").join("config");
        for key in config.keys() {
            // Exit status 5: the key was not set, nothing to remove.
            run_git_config(&file, &["--unset-all", key], &[0, 5])?;
        }
        for (key, value) in &config.entries {
            run_git_config(&file, &["--add", key, value], &[0])?;
        }
        Ok(())
    }
}

fn run_git_config(file: &Path, args: &[&str], accepted: &[i32]) -> io::Result<()> {
    let output = Command::new("git")
        .arg("config")
        .arg("--file")
        .arg(file)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()?;
    match output.status.code() {
        Some(code) if accepted.contains(&code) => Ok(()),
        code => Err(io::Error::other(format!(
            "`git config --file {}` failed with {}: {}",
            file.display(),
            code.map_or_else(
                || "a signal".to_string(),
                |code| format!("exit status {code}")
            ),
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Writes `text` as the whole file at `path`, readable by its owner only.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    io::Write::write_all(&mut file, text.as_bytes())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(known_hosts: Option<KnownHostsMode>) -> SshFiles {
        SshFiles {
            config: PathBuf::from("/storage/narsor/git-ssh/api/ssh_config"),
            temp_base: PathBuf::from("/tmp/narsor-runner-1"),
            known_hosts,
        }
    }

    fn ssh_remote() -> RemoteKind {
        RemoteKind::Ssh {
            host: "git.example.com".to_string(),
            port: 22,
        }
    }

    #[test]
    fn an_https_secret_answers_only_for_the_remotes_host() {
        let secret = Path::new("/secrets/gitlab-token");
        let cases = [
            (
                "https://gitlab.example.com/team/api.git",
                "credential.https://gitlab.example.com.helper",
            ),
            (
                "https://ci@gitlab.example.com:8443/team/api.git",
                "credential.https://gitlab.example.com:8443.helper",
            ),
        ];
        for kind in [GitSecretKind::Token, GitSecretKind::UserPassword] {
            for (remote, key) in cases {
                let config =
                    task_git_config(remote, &RemoteKind::Https, kind, secret, &files(None))
                        .unwrap();

                assert_eq!(config.keys(), [key], "{remote}");
                assert_eq!(config.entries[0], (key.to_string(), String::new()));
                assert!(config.entries[1].1.contains("cat '/secrets/gitlab-token'"));
                assert!(config.ssh_config.is_none());
            }
        }
    }

    #[test]
    fn an_ssh_key_is_copied_for_one_run_below_the_runners_base() {
        let config = task_git_config(
            "git@git.example.com:team/api.git",
            &ssh_remote(),
            GitSecretKind::SshKey,
            Path::new("/secrets/deploy-key"),
            &files(None),
        )
        .unwrap();

        assert_eq!(config.keys(), ["core.sshCommand", "ssh.variant"]);
        assert_eq!(config.entries[1].1, "ssh");
        let command = &config.entries[0].1;
        assert!(
            command.contains("mktemp -d '/tmp/narsor-runner-1/narsor-ssh.XXXXXX'"),
            "{command}"
        );
        assert!(command.contains("umask 077"), "{command}");
        assert!(command.contains("sub(/\\r$/, \"\")"), "{command}");
        assert!(
            command.contains("'/secrets/deploy-key' > \"$d/id\""),
            "{command}"
        );
        assert!(command.contains("trap 'rm -rf \"$d\"' EXIT"), "{command}");
        assert!(
            command.contains("ssh -F '/storage/narsor/git-ssh/api/ssh_config' \"$@\""),
            "{command}"
        );
    }

    #[test]
    fn the_ssh_config_puts_the_repository_host_before_the_users_own_config() {
        let strict = Some(KnownHostsMode::Strict {
            file: PathBuf::from("/storage/narsor/git-ssh/known_hosts"),
        });
        let cases = [
            (
                None,
                "Host git.example.com\n  IdentityFile ${NARSOR_GIT_KEY}\n  IdentitiesOnly yes\n\
                 Match all\nInclude ~/.ssh/config\n",
            ),
            (
                strict,
                "Host git.example.com\n  IdentityFile ${NARSOR_GIT_KEY}\n  IdentitiesOnly yes\n  \
                 UserKnownHostsFile \"/storage/narsor/git-ssh/known_hosts\"\n  \
                 GlobalKnownHostsFile /dev/null\n  HashKnownHosts no\n  \
                 StrictHostKeyChecking yes\nMatch all\nInclude ~/.ssh/config\n",
            ),
        ];
        for (known_hosts, expected) in cases {
            let ssh = files(known_hosts);
            let config = task_git_config(
                "ssh://git@git.example.com/team/api.git",
                &ssh_remote(),
                GitSecretKind::SshKey,
                Path::new("/secrets/deploy-key"),
                &ssh,
            )
            .unwrap();

            assert_eq!(config.ssh_config, Some((ssh.config, expected.to_string())));
        }
    }

    #[test]
    fn a_secret_that_does_not_fit_or_an_unsafe_path_is_refused() {
        let token_over_ssh = task_git_config(
            "git@git.example.com:team/api.git",
            &ssh_remote(),
            GitSecretKind::Token,
            Path::new("/secrets/token"),
            &files(None),
        );
        assert!(matches!(
            token_over_ssh,
            Err(GitSecretError::KindMismatch { .. })
        ));

        let quoted = task_git_config(
            "https://gitlab.example.com/team/api.git",
            &RemoteKind::Https,
            GitSecretKind::Token,
            Path::new("/secrets/it's"),
            &files(None),
        );
        assert!(matches!(quoted, Err(GitSecretError::UnsafePath { .. })));
    }
}
