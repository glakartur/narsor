//! The secret of one git step: what kind it is, and how it reaches git.
//!
//! The kind comes from the format of the value, so a secret needs no kind
//! field in any store, and a token file from before keeps working (R6):
//!
//! | Value | Kind |
//! | --- | --- |
//! | starts with a private-key header (`-----BEGIN … PRIVATE KEY-----`) | [`GitSecretKind::SshKey`] |
//! | first line starts with `username=` or `password=` | [`GitSecretKind::UserPassword`], only as exactly these two lines |
//! | anything else | [`GitSecretKind::Token`], one line only |
//!
//! A secret value never goes into an argument, an environment variable or
//! a problem text. A token or a user name and password reaches git through
//! a one-shot credential helper that reads the file itself. An SSH key is
//! copied to a `0600` file in a new `0700` folder ([`PrivateKeyCopy`]),
//! because `ssh` refuses a key that the group can read (Kubernetes projects
//! secrets as `0440`), and the copy is removed when the git step ends.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use narsor_shared::git::RemoteKind;
use thiserror::Error;

/// What a git secret holds, as its format says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSecretKind {
    /// An HTTPS token; git gets it with the user name `x-access-token`.
    Token,
    /// An HTTPS user name and password, as `username=` and `password=` lines.
    UserPassword,
    /// An SSH private key without a passphrase.
    SshKey,
}

impl GitSecretKind {
    /// The kind in words, for a problem text.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Token => "a token",
            Self::UserPassword => "a user name and password",
            Self::SshKey => "an SSH private key",
        }
    }

    /// Refuses a secret that cannot work with `remote`: an SSH key needs an
    /// SSH remote, a token or a password an `https` remote.
    pub fn check_fits(self, remote: &RemoteKind) -> Result<(), GitSecretError> {
        let fits = matches!(
            (self, remote),
            (Self::SshKey, RemoteKind::Ssh { .. })
                | (Self::Token | Self::UserPassword, RemoteKind::Https)
        );
        if fits {
            return Ok(());
        }
        Err(GitSecretError::KindMismatch {
            kind: self,
            remote: match remote {
                RemoteKind::Https => "an https:// remote",
                RemoteKind::Ssh { .. } => "an SSH remote",
            },
        })
    }
}

/// Why a git secret cannot be used. No variant carries the secret value.
#[derive(Debug, Error)]
pub enum GitSecretError {
    /// The secret file could not be read.
    #[error("cannot read the git secret '{}': {source}", path.display())]
    Read {
        /// The secret file.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: io::Error,
    },
    /// A value meant as a user name and password has another format.
    #[error(
        "the git secret looks like a user name and password, but it is not exactly two lines \
         'username=<name>' and 'password=<password>'"
    )]
    UserPasswordFormat,
    /// A token value has more than one line.
    #[error(
        "the git secret is not a token: it has more than one line (a user name and password \
         is exactly the two lines 'username=<name>' and 'password=<password>', an SSH key \
         starts with '-----BEGIN … PRIVATE KEY-----')"
    )]
    MultiLineToken,
    /// The SSH key is protected by a passphrase.
    #[error("the git secret is an SSH key with a passphrase; use a key without a passphrase")]
    KeyWithPassphrase,
    /// The secret kind does not fit the remote.
    #[error("the git secret is {}, which cannot be used with {remote}", kind.describe())]
    KindMismatch {
        /// The kind of the secret.
        kind: GitSecretKind,
        /// The remote kind, in words.
        remote: &'static str,
    },
    /// A path that git would read through a shell holds a quote or a newline.
    #[error("the path '{}' may not contain a quote or a newline", path.display())]
    UnsafePath {
        /// The refused path.
        path: PathBuf,
    },
    /// An SSH key secret was given, but no private folder for its copy.
    #[error("an SSH key secret needs a private folder for its copy, and none was given")]
    NoKeyFolder,
    /// The private copy of an SSH key could not be made.
    #[error("cannot make the private copy of the SSH key in '{}': {source}", path.display())]
    KeyCopy {
        /// The path that failed.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: io::Error,
    },
}

/// The kind of the secret `value`, or why it cannot be used. The problem
/// never contains the value.
pub fn secret_kind(value: &str) -> Result<GitSecretKind, GitSecretError> {
    let trimmed = value.trim_start();
    if is_private_key(trimmed) {
        if has_passphrase(trimmed) {
            return Err(GitSecretError::KeyWithPassphrase);
        }
        return Ok(GitSecretKind::SshKey);
    }

    let body = without_one_line_end(value);
    if body.starts_with("username=") || body.starts_with("password=") {
        return check_user_password(body).map(|()| GitSecretKind::UserPassword);
    }
    if body.contains('\n') {
        return Err(GitSecretError::MultiLineToken);
    }
    Ok(GitSecretKind::Token)
}

/// The kind of the secret in `file`; see [`secret_kind`].
pub fn read_secret_kind(file: &Path) -> Result<GitSecretKind, GitSecretError> {
    let value = read_secret(file)?;
    secret_kind(&value)
}

fn read_secret(file: &Path) -> Result<String, GitSecretError> {
    fs::read(file)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|source| GitSecretError::Read {
            path: file.to_path_buf(),
            source,
        })
}

/// `value` without one trailing `\n` or `\r\n`.
fn without_one_line_end(value: &str) -> &str {
    value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
        .unwrap_or(value)
}

fn check_user_password(body: &str) -> Result<(), GitSecretError> {
    let lines: Vec<&str> = body
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let value_of = |key: &str| {
        let found: Vec<&str> = lines
            .iter()
            .filter_map(|line| line.strip_prefix(key))
            .collect();
        (found.len() == 1 && !found[0].is_empty()).then_some(())
    };
    match (lines.len(), value_of("username="), value_of("password=")) {
        (2, Some(()), Some(())) => Ok(()),
        _ => Err(GitSecretError::UserPasswordFormat),
    }
}

fn is_private_key(value: &str) -> bool {
    let first = value.lines().next().unwrap_or("").trim_end();
    first.starts_with("-----BEGIN ") && first.ends_with("PRIVATE KEY-----")
}

/// Whether a private key is protected by a passphrase, as far as its
/// format shows it without the passphrase: a PEM key with an `ENCRYPTED`
/// header or of the PKCS#8 encrypted type, or an `openssh-key-v1` key whose
/// cipher is not `none`.
fn has_passphrase(key: &str) -> bool {
    let first = key.lines().next().unwrap_or("").trim_end();
    if first.contains("ENCRYPTED PRIVATE KEY") || key.contains("Proc-Type: 4,ENCRYPTED") {
        return true;
    }
    if first != "-----BEGIN OPENSSH PRIVATE KEY-----" {
        return false;
    }
    let body: String = key
        .lines()
        .skip(1)
        .take_while(|line| !line.starts_with("-----END "))
        .map(str::trim)
        .collect();
    let Ok(bytes) = STANDARD.decode(body) else {
        // Not readable here; `ssh` gives its own error.
        return false;
    };
    openssh_cipher(&bytes).is_some_and(|cipher| cipher != b"none")
}

/// The cipher name of an `openssh-key-v1` key blob.
fn openssh_cipher(blob: &[u8]) -> Option<&[u8]> {
    let rest = blob.strip_prefix(b"openssh-key-v1\0")?;
    let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    rest.get(4..4 + length)
}

/// `path` in single quotes for a shell, or a refusal when it holds a quote
/// or a newline (which the quotes could not keep in).
pub(crate) fn shell_quoted(path: &Path) -> Result<String, GitSecretError> {
    ensure_quotable(path, &['\'', '\n'])?;
    Ok(format!("'{}'", path.to_string_lossy()))
}

/// Refuses `path` when it holds any of `refused` (the characters its
/// quotes could not keep in).
pub(crate) fn ensure_quotable(path: &Path, refused: &[char]) -> Result<(), GitSecretError> {
    if path.to_string_lossy().contains(refused) {
        return Err(GitSecretError::UnsafePath {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// The credential helper (a `credential.helper` value) that answers git
/// with the secret in `file` of `kind`, reading the file itself at every
/// call: the value is never an argument, an environment variable or a line
/// of a git configuration. A token goes with the user name
/// `x-access-token`, which GitHub and GitLab both accept; a user name and
/// password (already checked by [`secret_kind`]) are printed as they are.
/// `None` for an SSH key, which reaches git through `ssh`.
pub(crate) fn credential_helper(
    kind: GitSecretKind,
    file: &Path,
) -> Result<Option<String>, GitSecretError> {
    let file = shell_quoted(file)?;
    Ok(match kind {
        GitSecretKind::Token => Some(format!(
            "!f() {{ test \"$1\" = get || exit 0; \
             printf 'username=x-access-token\\n'; \
             printf 'password=%s\\n' \"$(cat {file})\"; }}; f"
        )),
        GitSecretKind::UserPassword => Some(format!(
            "!f() {{ test \"$1\" = get || exit 0; \
             printf '%s\\n' \"$(cat {file})\"; }}; f"
        )),
        GitSecretKind::SshKey => None,
    })
}

/// A private copy of an SSH key for one git step: a `0600` file in a new
/// `0700` folder. The folder is removed when the copy is dropped, so the key
/// is gone after the step, whether it succeeded or failed.
#[derive(Debug)]
pub struct PrivateKeyCopy {
    dir: PathBuf,
    key: PathBuf,
}

impl PrivateKeyCopy {
    /// Copies the key in `secret` into a new folder below `parent`, a
    /// private place of the caller (made when missing).
    pub fn create(secret: &Path, parent: &Path) -> Result<Self, GitSecretError> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

        let value = read_secret(secret)?;
        let copy_error = |path: &Path| {
            let path = path.to_path_buf();
            move |source| GitSecretError::KeyCopy { path, source }
        };
        fs::create_dir_all(parent).map_err(copy_error(parent))?;
        let dir = parent.join(format!("ssh-key-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(copy_error(&dir))?;
        // From here on, a failure removes the folder.
        let copy = Self {
            key: dir.join("id"),
            dir,
        };
        fs::set_permissions(&copy.dir, fs::Permissions::from_mode(0o700))
            .map_err(copy_error(&copy.dir))?;

        // `ssh` refuses a key without its final line end.
        let mut key = value.trim().replace("\r\n", "\n");
        key.push('\n');
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&copy.key)
            .map_err(copy_error(&copy.key))?;
        file.write_all(key.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(copy_error(&copy.key))?;
        fs::set_permissions(&copy.key, fs::Permissions::from_mode(0o600))
            .map_err(copy_error(&copy.key))?;
        Ok(copy)
    }

    /// The key file to give `ssh -i`.
    pub fn path(&self) -> &Path {
        &self.key
    }
}

impl Drop for PrivateKeyCopy {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.dir) {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %self.dir.display(),
                    "could not remove the private SSH key copy: {error}"
                );
            }
        }
    }
}

/// A git secret made ready for one git step: the credential helper options
/// of a token or a user name and password, or the private copy of an SSH
/// key. Drop it when the step ends; that removes the key copy.
#[derive(Debug, Default)]
pub struct PreparedSecret {
    helper: Option<String>,
    key: Option<PrivateKeyCopy>,
}

impl PreparedSecret {
    /// Reads `secret_file` (nothing to do when `None`), checks its kind
    /// against `remote` (when the remote is one the shared policy knows),
    /// and makes the helper or the key copy (below `key_dir`).
    pub fn prepare(
        secret_file: Option<&Path>,
        remote: Option<&RemoteKind>,
        key_dir: Option<&Path>,
    ) -> Result<Self, GitSecretError> {
        let Some(file) = secret_file else {
            return Ok(Self::default());
        };
        let kind = read_secret_kind(file)?;
        if let Some(remote) = remote {
            kind.check_fits(remote)?;
        }
        Ok(match kind {
            GitSecretKind::Token | GitSecretKind::UserPassword => Self {
                helper: credential_helper(kind, file)?
                    .map(|helper| format!("credential.helper={helper}")),
                key: None,
            },
            GitSecretKind::SshKey => {
                let parent = key_dir.ok_or(GitSecretError::NoKeyFolder)?;
                Self {
                    helper: None,
                    key: Some(PrivateKeyCopy::create(file, parent)?),
                }
            }
        })
    }

    /// The git options to put before the subcommand: the credential helper
    /// as the only one, or nothing.
    pub fn config_args(&self) -> Vec<&str> {
        match &self.helper {
            Some(helper) => super::provisioner::pinned_credential_args(helper).to_vec(),
            None => Vec::new(),
        }
    }

    /// The private SSH key copy, for the SSH command.
    pub fn key(&self) -> Option<&Path> {
        self.key.as_ref().map(PrivateKeyCopy::path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// `openssh-key-v1\0`, then the cipher name `none`.
    const OPENSSH_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
        b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAAB\n\
        -----END OPENSSH PRIVATE KEY-----\n";
    /// `openssh-key-v1\0`, then the cipher name `aes256-ctr`.
    const OPENSSH_KEY_WITH_PASSPHRASE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
        b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0\n\
        -----END OPENSSH PRIVATE KEY-----\n";

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("narsor-git-secret-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_format_of_a_secret_says_its_kind() {
        let cases: [(&str, GitSecretKind); 7] = [
            ("ghp_token", GitSecretKind::Token),
            ("ghp_token\n", GitSecretKind::Token),
            ("ghp_token\r\n", GitSecretKind::Token),
            ("username=ann\npassword=s3cret\n", GitSecretKind::UserPassword),
            ("password=s3cret\r\nusername=ann", GitSecretKind::UserPassword),
            (OPENSSH_KEY, GitSecretKind::SshKey),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----\n",
                GitSecretKind::SshKey,
            ),
        ];
        for (value, kind) in cases {
            assert_eq!(secret_kind(value).unwrap(), kind, "{value:?}");
        }
    }

    #[test]
    fn a_secret_of_an_unusable_format_is_refused_without_its_value() {
        let cases = [
            "username=s3cret-user",
            "username=ann\npassword=s3cret\nextra=s3cret",
            "username=ann\ntoken=s3cret",
            "password=s3cret\npassword=s3cret",
            "username=\npassword=s3cret",
            "s3cret\nsecond-s3cret",
            "s3cret\n\n",
            OPENSSH_KEY_WITH_PASSPHRASE,
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\ns3cret\n-----END RSA PRIVATE KEY-----",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\ns3cret\n-----END ENCRYPTED PRIVATE KEY-----",
        ];
        for value in cases {
            let problem = secret_kind(value).expect_err(value).to_string();
            assert!(!problem.contains("s3cret"), "{problem}");
        }
    }

    #[test]
    fn a_secret_that_does_not_fit_the_remote_is_refused_without_its_value() {
        let dir = scratch();
        let ssh = RemoteKind::Ssh {
            host: "git.example.com".to_string(),
            port: 22,
        };
        let cases = [
            (OPENSSH_KEY, RemoteKind::Https),
            ("s3cret-token", ssh.clone()),
            ("username=ann\npassword=s3cret", ssh),
        ];
        for (value, remote) in cases {
            let file = dir.join("secret");
            fs::write(&file, value).unwrap();
            let problem = PreparedSecret::prepare(Some(&file), Some(&remote), Some(&dir))
                .expect_err(value)
                .to_string();
            assert!(problem.contains("cannot be used with"), "{problem}");
            assert!(!problem.contains("s3cret"), "{problem}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_credential_helpers_carry_the_file_path_and_never_the_value() {
        let dir = scratch();
        let cases = [
            ("s3cret-token", "username=x-access-token"),
            ("username=ann\npassword=s3cret", "cat '"),
        ];
        for (value, helper_text) in cases {
            let file = dir.join("secret");
            fs::write(&file, value).unwrap();
            let prepared =
                PreparedSecret::prepare(Some(&file), Some(&RemoteKind::Https), None).unwrap();
            let args = prepared.config_args().join(" ");
            assert!(args.contains(helper_text), "{args}");
            assert!(args.contains(&file.display().to_string()), "{args}");
            assert!(!args.contains("s3cret"), "{args}");
            assert!(prepared.key().is_none());
        }
        let quoted = dir.join("it's");
        fs::write(&quoted, "username=ann\npassword=s3cret").unwrap();
        assert!(matches!(
            PreparedSecret::prepare(Some(&quoted), None, None),
            Err(GitSecretError::UnsafePath { .. })
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ssh_key_copy_is_private_and_gone_when_the_step_ends() {
        let dir = scratch();
        let secret = dir.join("deploy-key");
        fs::write(&secret, OPENSSH_KEY.trim_end()).unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o440)).unwrap();
        let ssh = RemoteKind::Ssh {
            host: "git.example.com".to_string(),
            port: 22,
        };
        let key_dir = dir.join("private");

        let prepared = PreparedSecret::prepare(Some(&secret), Some(&ssh), Some(&key_dir)).unwrap();
        let key = prepared.key().expect("a key copy").to_path_buf();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&key), 0o600);
        assert_eq!(mode(key.parent().unwrap()), 0o700);
        assert_eq!(fs::read_to_string(&key).unwrap(), OPENSSH_KEY);
        assert!(prepared.config_args().is_empty());

        // The end of the step; a failed clone is covered in `provisioner`.
        drop(prepared);
        assert!(!key.exists());
        assert!(!key.parent().unwrap().exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
