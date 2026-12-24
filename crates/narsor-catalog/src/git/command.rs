//! The `git` command as Narsor runs it: what it may use of the user's own
//! setup, which remotes and refs it accepts, and how a text of git loses the
//! credentials of a URL.

use std::path::{Path, PathBuf};
use std::process::Command;

use narsor_shared::git::without_credentials;

use super::error::{Result, WorkspaceError};
use super::git_secret::GitSecretError;
use super::git_ssh::{apply_ssh, GitSsh};

/// How much of the user's own git setup a clone may use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GitAccess {
    /// All of it: `~/.gitconfig`, credential helpers, `url.*.insteadOf`
    /// rewrites, SSH keys and agent — what makes the user's private
    /// repositories simply clone.
    #[default]
    User,
    /// None of it, for a runner told to use only the pinned credential, or
    /// for a remote that a shared catalog set named: HOME is `home`, git reads
    /// no global or system configuration, has no SSH agent, SSH config or
    /// askpass helper, speaks `https` and `ssh` only and follows no
    /// redirect. The pinned credential is the only one it has.
    PinnedOnly {
        /// The HOME git runs with: one holding nothing of the user's.
        home: PathBuf,
    },
}

/// The variables through which git would reach the user's own credentials
/// or configuration, none of which a [`GitAccess::PinnedOnly`] clone sees.
pub use narsor_shared::git::USER_GIT_ACCESS_ENVS;

/// A `git` command that never prompts and is restricted as `access` says.
/// A pinned one gets Narsor's isolated SSH command, with no known hosts of
/// its own (see [`git_command_with`]).
pub fn git_command(args: &[&str], access: &GitAccess) -> Command {
    git_command_with(args, access, &GitSsh::default(), None)
        .expect("an SSH command without paths has nothing to refuse")
}

/// [`git_command`] with Narsor's SSH setup `ssh` and the private SSH key
/// copy `key` (see [`super::git_ssh::ssh_command`]). Refused when a path of
/// the SSH command holds a quote or a newline.
pub fn git_command_with(
    args: &[&str],
    access: &GitAccess,
    ssh: &GitSsh,
    key: Option<&Path>,
) -> std::result::Result<Command, GitSecretError> {
    let mut command = Command::new("git");
    command.args(args).env("GIT_TERMINAL_PROMPT", "0");
    restrict_git_access(&mut command, access);
    apply_ssh(&mut command, access, ssh, key)?;
    Ok(command)
}

/// Takes from `command` what `access` does not allow of the user's own git
/// setup. A [`GitAccess::PinnedOnly`] git also follows no HTTP redirect and
/// speaks only `https` and `ssh` (no `file`, `ext` or other transport, also
/// not for a submodule). The user's own access keeps its transports, so its
/// `insteadOf` rewrites keep working; the textual remote policy applies.
pub fn restrict_git_access(command: &mut Command, access: &GitAccess) {
    if let GitAccess::PinnedOnly { home } = access {
        for name in USER_GIT_ACCESS_ENVS {
            command.env_remove(name);
        }
        command
            .env("HOME", home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.followRedirects")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env("GIT_ALLOW_PROTOCOL", "https:ssh");
    }
}

/// The git options that make `helper` (a `credential.helper=...` option of
/// [`super::git_secret::credential_helper`])
/// the only credential helper: the empty value first drops every helper the
/// image configured, so the pinned credential is the only one git asks.
pub fn pinned_credential_args(helper: &str) -> [&str; 4] {
    ["-c", "credential.helper=", "-c", helper]
}

/// Rejects a remote `git` would not read as a plain URL.
///
/// Two cases matter. A value starting with `-` is read as an option, and the
/// `ext::` transport makes `git` run an arbitrary command. Neither is reachable
/// from a hand-written workflow by accident, but a remote can come from
/// `{{ inputs.* }}`, which is supplied when the workflow is *run* rather than
/// when it is authored — a lower trust level than the file itself.
pub fn check_remote(repository: &str, remote: &str) -> Result<()> {
    let reason = if remote.trim().is_empty() {
        Some("it is empty")
    } else if remote.starts_with('-') {
        Some("a value starting with '-' is read by git as an option")
    } else if remote
        .get(..5)
        .is_some_and(|start| start.eq_ignore_ascii_case("ext::"))
    {
        Some("the ext:: transport makes git execute an arbitrary command")
    } else {
        None
    };

    match reason {
        Some(reason) => Err(WorkspaceError::UnsafeRemote {
            repository: repository.to_string(),
            remote: without_credentials(remote),
            reason: reason.to_string(),
        }),
        None => Ok(()),
    }
}

/// Longest reference accepted: the name limit of a file on common systems,
/// since git keeps a branch as a file.
const MAX_REF_LEN: usize = 255;

/// Rejects a reference `git` would read as an option rather than a revision,
/// one with control characters, and one too long to be a branch.
pub fn check_ref(repository: &str, git_ref: &str) -> Result<()> {
    let reason = if git_ref.trim().is_empty() {
        Some("it is empty")
    } else if git_ref.starts_with('-') {
        Some("a value starting with '-' is read by git as an option")
    } else if git_ref.chars().any(char::is_control) {
        Some("it contains a control character")
    } else if git_ref.len() > MAX_REF_LEN {
        Some("it is too long")
    } else {
        None
    };

    match reason {
        Some(reason) => Err(WorkspaceError::UnsafeRef {
            repository: repository.to_string(),
            git_ref: git_ref.to_string(),
            reason: reason.to_string(),
        }),
        None => Ok(()),
    }
}

/// Replaces the user and password of any `scheme://user:password@host` URL
/// with `***`.
///
/// `git` echoes the remote back in most of its error messages, so a remote
/// carrying an embedded token would otherwise write that token into
/// `state.json` and into the log the moment a clone fails. Redaction happens
/// where the error is built, so no call site can forget it.
///
/// A token is often the user name, so only the user `git` of an SSH remote
/// stays. The host starts after the last `@`, because a password can hold
/// one. A password with a `/` is not found here: only [`redact_remote`],
/// which knows the remote, hides it.
pub fn redact_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(marker) = rest.find("://") {
        let (before, after) = rest.split_at(marker + 3);
        out.push_str(before);

        // The authority ends at the first '/', or at whitespace when the URL
        // carries no path at all.
        let end = after
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(after.len());
        let (authority, tail) = after.split_at(end);

        match authority.rsplit_once('@') {
            Some((user, host)) if user != "git" => {
                out.push_str("***@");
                out.push_str(host);
            }
            _ => out.push_str(authority),
        }
        rest = tail;
    }

    out.push_str(rest);
    out
}

/// `text` without the credentials of the remote `url` or of any other URL
/// in it. Git repeats a remote as it was written, and that may hold a token
/// in a form [`redact_credentials`] alone does not see.
pub fn redact_remote(text: &str, url: &str) -> String {
    redact_credentials(&text.replace(url, &without_credentials(url)))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::git_secret::PreparedSecret;

    /// `program` started from the user's shell, with their own git setup:
    /// a `~/.gitconfig`, a global configuration, an SSH agent and an
    /// askpass helper.
    fn as_the_user(root: &Path, program: &str, args: &[&str]) -> Command {
        let home = root.join("users-home");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join(".gitconfig"),
            "[credential]\n\thelper = users-home-helper\n",
        )
        .unwrap();
        let global = root.join("users-global");
        fs::write(&global, "[credential]\n\thelper = users-global-helper\n").unwrap();
        let mut command = Command::new(program);
        command
            .args(args)
            .env("HOME", &home)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("SSH_AUTH_SOCK", root.join("agent.sock"))
            .env("GIT_ASKPASS", "users-askpass");
        command
    }

    fn stdout(mut command: Command) -> String {
        let output = command.output().expect("run the command");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn restricted(mut command: Command, access: &GitAccess) -> Command {
        restrict_git_access(&mut command, access);
        command
    }

    #[test]
    fn a_text_of_git_shows_no_user_and_no_password_of_a_url() {
        // (the remote, what is left of it when it is known, and when a text
        // only repeats it)
        for (remote, known, repeated) in [
            ("https://S3@host/x", "https://host/x", "https://***@host/x"),
            (
                "https://S3:x-oauth-basic@host/x",
                "https://host/x",
                "https://***@host/x",
            ),
            (
                "https://user:p@S3@host/x",
                "https://host/x",
                "https://***@host/x",
            ),
            (
                "https://user:p?S3@host/x",
                "...@host/x",
                "https://***@host/x",
            ),
            ("https://user:p/S3@host/x", "...@host/x", ""),
            ("https://user:1/S3@host/x", "...@host/x", ""),
            ("https://user:p#S3@host", "...@host", "https://***@host"),
            ("ssh://git@host/x", "ssh://host/x", "ssh://git@host/x"),
            ("https://host/x", "https://host/x", "https://host/x"),
        ] {
            let text = |remote: &str| format!("fatal: '{remote}/' not found; see https://a/b");

            let shown = redact_remote(&text(remote), remote);

            assert_eq!(shown, text(known), "{remote}");
            assert!(!shown.contains("S3"), "{shown}");
            if !repeated.is_empty() {
                assert_eq!(redact_credentials(&text(remote)), text(repeated));
            }
        }
    }

    #[test]
    fn a_remote_that_git_reads_as_an_option_or_a_command_is_refused() {
        for remote in ["", "-u", "ext::sh -c id", "EXT::sh"] {
            assert!(check_remote("r", remote).is_err(), "{remote}");
        }
        // Not a boundary of a character after five bytes.
        for remote in ["https://host/x", "abcdé", "żółw", "ext"] {
            assert!(check_remote("r", remote).is_ok(), "{remote}");
        }
    }

    #[test]
    fn a_pinned_only_git_uses_none_of_the_users_own_setup() {
        let root = std::env::temp_dir().join(format!("narsor-git-access-{}", uuid::Uuid::new_v4()));
        let private = root.join("private-home");
        fs::create_dir_all(&private).unwrap();
        let pinned = GitAccess::PinnedOnly {
            home: private.clone(),
        };
        let helpers = ["config", "--get-all", "credential.helper"];

        let user = as_the_user(&root, "git", &helpers);
        assert_eq!(
            stdout(restricted(user, &GitAccess::User)),
            "users-global-helper"
        );

        let pinned_git = as_the_user(&root, "git", &helpers);
        assert_eq!(stdout(restricted(pinned_git, &pinned)), "");

        let redirects = as_the_user(&root, "git", &["config", "--get", "http.followRedirects"]);
        assert_eq!(stdout(restricted(redirects, &pinned)), "false");

        let env = stdout(restricted(as_the_user(&root, "env", &[]), &pinned));
        let lines: Vec<&str> = env.lines().collect();
        assert!(
            lines.contains(&format!("HOME={}", private.display()).as_str()),
            "{env}"
        );
        assert!(lines.contains(&"GIT_CONFIG_GLOBAL=/dev/null"), "{env}");
        assert!(lines.contains(&"GIT_ALLOW_PROTOCOL=https:ssh"), "{env}");
        assert!(!env.contains("SSH_AUTH_SOCK="), "{env}");
        assert!(!env.contains("GIT_ASKPASS="), "{env}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_built_git_command_carries_secret_paths_and_never_secret_values() {
        let root = std::env::temp_dir().join(format!("narsor-git-secret-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let secret = root.join("secret");
        fs::write(&secret, "username=ann\npassword=s3cret\n").unwrap();
        let prepared = PreparedSecret::prepare(
            Some(&secret),
            Some(&narsor_shared::git::RemoteKind::Https),
            None,
        )
        .unwrap();
        let mut args = prepared.config_args();
        args.extend(["ls-remote", "--", "https://git.example.com/a.git"]);
        let ssh = GitSsh {
            known_hosts: Some(crate::git::git_ssh::KnownHostsMode::AcceptNew {
                file: root.join("known_hosts"),
            }),
            isolate_user_ssh: false,
        };
        let pinned = GitAccess::PinnedOnly { home: root.clone() };
        let command = git_command_with(&args, &pinned, &ssh, None).unwrap();

        let built: Vec<String> = command
            .get_args()
            .chain(command.get_envs().filter_map(|(_, value)| value))
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        assert!(
            built.iter().any(|part| part.contains("secret'")),
            "{built:?}"
        );
        assert!(
            built.iter().all(|part| !part.contains("s3cret")),
            "{built:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
