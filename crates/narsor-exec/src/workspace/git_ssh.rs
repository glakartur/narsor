//! The SSH command Narsor gives git (`GIT_SSH_COMMAND`), and the host key
//! problems that `ssh` reports.
//!
//! | Git access | Known-hosts mode | SSH settings |
//! | --- | --- | --- |
//! | pinned | any or none | `-F /dev/null`, `BatchMode`, timeout, no agent, only the given key, Narsor's known hosts when given |
//! | user | given | `BatchMode`, timeout, Narsor's known hosts; `-F /dev/null` and no agent only with [`GitSsh::isolate_user_ssh`] |
//! | user | none | nothing, or only `-i <key> -o IdentitiesOnly=yes` for a Narsor SSH key |
//!
//! Docker and Kubernetes tasks clone with the user's access in a private
//! HOME that holds the SSH keys and config that secrets deliver there: they
//! give a known-hosts mode and keep the HOME's SSH config. A trusted
//! process-mode task gives no mode and keeps the user's whole SSH setup.
//!
//! Every known-hosts mode reads only Narsor's file
//! (`GlobalKnownHostsFile=/dev/null`) and writes names unhashed
//! (`HashKnownHosts=no`), so a forget command finds a host by its name.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use narsor_shared::git::DEFAULT_SSH_PORT;

use super::git_secret::{shell_quoted, GitSecretError};
use super::provisioner::GitAccess;

/// How long `ssh` may take to connect, in seconds.
pub const SSH_CONNECT_TIMEOUT_SECS: u32 = 30;

/// Which host keys `ssh` accepts, and where it reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownHostsMode {
    /// Records the key of a host met for the first time in `file`, and
    /// checks every later connection against it. For a process that is the
    /// only writer of `file` (the server's set fetch).
    AcceptNew {
        /// The known-hosts file.
        file: PathBuf,
    },
    /// Connects only to hosts whose key is in `file` already. For a runner,
    /// whose controller recorded the keys before the launch.
    Strict {
        /// The known-hosts file.
        file: PathBuf,
    },
}

impl KnownHostsMode {
    pub(crate) fn file(&self) -> &Path {
        match self {
            Self::AcceptNew { file } | Self::Strict { file } => file,
        }
    }

    pub(crate) fn strict_checking(&self) -> &'static str {
        match self {
            Self::AcceptNew { .. } => "accept-new",
            Self::Strict { .. } => "yes",
        }
    }
}

/// What Narsor sets up for `ssh` beyond the git access.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSsh {
    /// Narsor's known hosts. `None` leaves host keys to the user's own SSH
    /// setup (a trusted process-mode task), or, with pinned access, to an
    /// empty HOME, where no host is known.
    pub known_hosts: Option<KnownHostsMode>,
    /// Ignore the HOME's SSH config, agent and keys. Always so for pinned
    /// access.
    pub isolate_user_ssh: bool,
}

/// The `GIT_SSH_COMMAND` for `access` and `ssh`, with `key` as the only
/// extra identity; `None` when Narsor sets nothing (the user's own access,
/// no known-hosts mode, no key). Refused when a path holds a quote or a
/// newline, because git runs the command through a shell.
pub fn ssh_command(
    access: &GitAccess,
    ssh: &GitSsh,
    key: Option<&Path>,
) -> Result<Option<String>, GitSecretError> {
    let isolate = ssh.isolate_user_ssh || matches!(access, GitAccess::PinnedOnly { .. });
    if !isolate && ssh.known_hosts.is_none() {
        return Ok(match key {
            Some(key) => Some(format!(
                "ssh -i {} -o IdentitiesOnly=yes",
                shell_quoted(key)?
            )),
            None => None,
        });
    }

    let mut parts: Vec<String> = vec!["ssh".to_string()];
    if isolate {
        parts.push("-F /dev/null".to_string());
    }
    parts.push("-o BatchMode=yes".to_string());
    parts.push(format!("-o ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"));
    if let Some(mode) = &ssh.known_hosts {
        parts.push(format!(
            "-o UserKnownHostsFile={}",
            shell_quoted(mode.file())?
        ));
        parts.push("-o GlobalKnownHostsFile=/dev/null".to_string());
        parts.push("-o HashKnownHosts=no".to_string());
        parts.push(format!(
            "-o StrictHostKeyChecking={}",
            mode.strict_checking()
        ));
    } else {
        // Isolated without a Narsor store: trust no host key at all, so the
        // connection fails closed instead of reading a HOME known_hosts.
        parts.push("-o UserKnownHostsFile=/dev/null".to_string());
        parts.push("-o GlobalKnownHostsFile=/dev/null".to_string());
        parts.push("-o StrictHostKeyChecking=yes".to_string());
    }
    if isolate {
        parts.push("-o IdentitiesOnly=yes".to_string());
        parts.push("-o IdentityAgent=none".to_string());
        if key.is_none() {
            // No default identity of the HOME: only a Narsor key is offered.
            parts.push("-o IdentityFile=none".to_string());
        }
    }
    if let Some(key) = key {
        parts.push(format!("-i {}", shell_quoted(key)?));
        if !isolate {
            parts.push("-o IdentitiesOnly=yes".to_string());
        }
    }
    Ok(Some(parts.join(" ")))
}

/// Sets the SSH command of [`ssh_command`] on `command`, replacing any
/// `GIT_SSH_COMMAND` or `GIT_SSH` of the caller; changes nothing when there
/// is no command.
pub(crate) fn apply_ssh(
    command: &mut Command,
    access: &GitAccess,
    ssh: &GitSsh,
    key: Option<&Path>,
) -> Result<(), GitSecretError> {
    if let Some(line) = ssh_command(access, ssh, key)? {
        command.env_remove("GIT_SSH").env("GIT_SSH_COMMAND", line);
    }
    Ok(())
}

/// A host key problem that `ssh` reported for a git step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyProblem {
    /// The host sent another key than the recorded one.
    Changed {
        /// The host, without brackets.
        host: String,
        /// The port.
        port: u16,
    },
    /// Strict checking, and no key is recorded for the host.
    Unknown {
        /// The host, without brackets.
        host: String,
        /// The port.
        port: u16,
    },
}

impl HostKeyProblem {
    /// The host the problem is about.
    pub fn host(&self) -> &str {
        match self {
            Self::Changed { host, .. } | Self::Unknown { host, .. } => host,
        }
    }

    /// The port the problem is about.
    pub fn port(&self) -> u16 {
        match self {
            Self::Changed { port, .. } | Self::Unknown { port, .. } => *port,
        }
    }
}

impl fmt::Display for HostKeyProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = super::known_hosts::host_pattern(self.host(), self.port());
        match self {
            Self::Changed { .. } => write!(
                f,
                "the SSH host key of {place} is not the recorded one (the host key changed, or \
                 another host answers)"
            ),
            Self::Unknown { .. } => write!(f, "no SSH host key is recorded for {place}"),
        }
    }
}

/// The host key problem in `stderr` of a failed git step, as OpenSSH words
/// it (`Host key for <host> has changed and you have requested strict
/// checking.`, `No <type> host key is known for <host> and you have
/// requested strict checking.`); `None` for any other failure.
pub fn host_key_problem(stderr: &str) -> Option<HostKeyProblem> {
    const STRICT: &str = " and you have requested strict checking.";
    for line in stderr.lines() {
        let line = line.trim();
        let Some(head) = line.strip_suffix(STRICT) else {
            continue;
        };
        if let Some(place) = head
            .strip_prefix("Host key for ")
            .and_then(|rest| rest.strip_suffix(" has changed"))
        {
            let (host, port) = split_place(place);
            return Some(HostKeyProblem::Changed { host, port });
        }
        if let Some((_, place)) = head
            .strip_prefix("No ")
            .and_then(|rest| rest.split_once(" host key is known for "))
        {
            let (host, port) = split_place(place);
            return Some(HostKeyProblem::Unknown { host, port });
        }
    }
    None
}

/// The host key problem of a failed step, named by the host and port of
/// the registered URL. The error text only says which problem it is: a host
/// it names never reaches the problem (and the forget command), and a text
/// that names another host is a plain failure.
pub fn registered_host_key_problem(
    stderr: &str,
    registered: Option<(&str, u16)>,
) -> Option<HostKeyProblem> {
    let (host, port) = registered?;
    let problem = host_key_problem(stderr)?;
    if !problem.host().eq_ignore_ascii_case(host) || problem.port() != port {
        return None;
    }
    let (host, port) = (host.to_string(), port);
    Some(match problem {
        HostKeyProblem::Changed { .. } => HostKeyProblem::Changed { host, port },
        HostKeyProblem::Unknown { .. } => HostKeyProblem::Unknown { host, port },
    })
}

/// `[host]:port` or `host` (port 22), as `ssh` names a host.
fn split_place(place: &str) -> (String, u16) {
    if let Some((host, port)) = place
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("]:"))
    {
        if let Ok(port) = port.parse() {
            return (host.to_string(), port);
        }
    }
    (place.to_string(), DEFAULT_SSH_PORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pinned() -> GitAccess {
        GitAccess::PinnedOnly {
            home: PathBuf::from("/private/home"),
        }
    }

    #[test]
    fn the_ssh_command_isolates_the_users_ssh_only_where_narsor_owns_the_setup() {
        let key = Path::new("/private/keys/id");
        let strict = GitSsh {
            known_hosts: Some(KnownHostsMode::Strict {
                file: PathBuf::from("/runner/known_hosts"),
            }),
            isolate_user_ssh: false,
        };
        let accept_new = GitSsh {
            known_hosts: Some(KnownHostsMode::AcceptNew {
                file: PathBuf::from("/state/known_hosts"),
            }),
            isolate_user_ssh: false,
        };

        let server = ssh_command(&pinned(), &accept_new, Some(key))
            .unwrap()
            .unwrap();
        for part in [
            "-F /dev/null",
            "-o BatchMode=yes",
            "-o UserKnownHostsFile='/state/known_hosts'",
            "-o GlobalKnownHostsFile=/dev/null",
            "-o HashKnownHosts=no",
            "-o StrictHostKeyChecking=accept-new",
            "-o IdentitiesOnly=yes",
            "-o IdentityAgent=none",
            "-i '/private/keys/id'",
        ] {
            assert!(server.contains(part), "{part} in {server}");
        }

        // Pinned access with no key and no store offers no HOME identity and
        // trusts no host key: it fails closed.
        let bare = ssh_command(&pinned(), &GitSsh::default(), None)
            .unwrap()
            .unwrap();
        for part in [
            "-o IdentityFile=none",
            "-o UserKnownHostsFile=/dev/null",
            "-o StrictHostKeyChecking=yes",
        ] {
            assert!(bare.contains(part), "{part} in {bare}");
        }
        assert!(!server.contains("IdentityFile=none"), "{server}");

        // A Docker or Kubernetes task keeps the HOME's SSH config.
        let task = ssh_command(&GitAccess::User, &strict, None)
            .unwrap()
            .unwrap();
        assert!(task.contains("-o StrictHostKeyChecking=yes"), "{task}");
        assert!(
            task.contains("UserKnownHostsFile='/runner/known_hosts'"),
            "{task}"
        );
        assert!(!task.contains("-F /dev/null"), "{task}");
        assert!(!task.contains("IdentityAgent"), "{task}");

        assert_eq!(
            ssh_command(&GitAccess::User, &GitSsh::default(), Some(key)).unwrap(),
            Some("ssh -i '/private/keys/id' -o IdentitiesOnly=yes".to_string())
        );
        assert_eq!(
            ssh_command(&GitAccess::User, &GitSsh::default(), None).unwrap(),
            None
        );
    }

    #[test]
    fn a_user_access_without_narsor_ssh_settings_keeps_the_callers_ssh_command() {
        let mut command = Command::new("env");
        command.env("GIT_SSH_COMMAND", "ssh -J jump");
        apply_ssh(&mut command, &GitAccess::User, &GitSsh::default(), None).unwrap();
        let output = String::from_utf8(command.output().unwrap().stdout).unwrap();
        assert!(output.contains("GIT_SSH_COMMAND=ssh -J jump"), "{output}");

        let mut command = Command::new("env");
        command.env("GIT_SSH_COMMAND", "ssh -J jump");
        apply_ssh(&mut command, &pinned(), &GitSsh::default(), None).unwrap();
        let output = String::from_utf8(command.output().unwrap().stdout).unwrap();
        assert!(!output.contains("-J jump"), "{output}");
        assert!(
            output.contains("GIT_SSH_COMMAND=ssh -F /dev/null"),
            "{output}"
        );
    }

    #[test]
    fn a_path_that_a_shell_would_misread_is_refused() {
        let ssh = GitSsh {
            known_hosts: Some(KnownHostsMode::Strict {
                file: PathBuf::from("/tmp/it's/known_hosts"),
            }),
            isolate_user_ssh: false,
        };
        assert!(ssh_command(&GitAccess::User, &ssh, None).is_err());
        assert!(ssh_command(
            &GitAccess::User,
            &GitSsh::default(),
            Some(Path::new("/tmp/a\nb"))
        )
        .is_err());
    }

    #[test]
    fn host_key_problems_are_read_from_the_openssh_text() {
        let changed = "\
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Offending ED25519 key in /state/known_hosts:3
Host key for [git.example.com]:2222 has changed and you have requested strict checking.
Host key verification failed.
fatal: Could not read from remote repository.";
        let unknown = "\
No ED25519 host key is known for git.example.com and you have requested strict checking.
Host key verification failed.
fatal: Could not read from remote repository.";
        let unrelated = "\
git@git.example.com: Permission denied (publickey).
fatal: Could not read from remote repository.";

        assert_eq!(
            host_key_problem(changed),
            Some(HostKeyProblem::Changed {
                host: "git.example.com".to_string(),
                port: 2222
            })
        );
        assert_eq!(
            host_key_problem(unknown),
            Some(HostKeyProblem::Unknown {
                host: "git.example.com".to_string(),
                port: 22
            })
        );
        assert_eq!(host_key_problem(unrelated), None);
    }
}
