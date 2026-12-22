//! The repository addresses approved on this computer (R13-R15), for a
//! controller serving a control plane beyond this machine in the `approve`
//! mode (`controller.local.remote_repositories`).
//!
//! One JSON file, `{state}/narsor-controller-local/repository-addresses.json`
//! (mode 0600, written through a temporary file renamed over it), holds:
//!
//! * the approved addresses, each with the time it was approved;
//! * the pending addresses — those a task asked for and nobody approved yet
//!   — each with the time it was first seen; only the newest
//!   [`PENDING_LIMIT`] are kept.
//!
//! An address is the literal remote text git gets. Nothing is normalized:
//! `https://host/a.git/` is another address than `https://host/a.git`. An
//! `https` address with a user-info part (`user@`, `user:password@`) is
//! never stored, so the file and its listing never hold a credential.
//!
//! Only this computer writes the file: the controller records pending
//! addresses, and `narsor-cli repository-address` (through the hidden
//! `narsor-controller local repository-address` helper) approves and
//! withdraws them. No server, API or wire path reaches it. A read-modify-
//! write holds an exclusive lock on `repository-addresses.json.lock`, so a
//! pending address recorded while somebody approves another is not lost.

use std::fs;
use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use narsor_shared::git::{check_git_remote, without_credentials, RemoteKind, RemoteWording};
use serde::{Deserialize, Serialize};

use super::paths::ControllerStatePaths;

/// How many pending addresses are kept: the newest ones.
pub const PENDING_LIMIT: usize = 100;

/// An approved address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedAddress {
    /// The literal remote text.
    pub address: String,
    /// When it was approved.
    pub approved_at: DateTime<Utc>,
}

/// An address a task asked for that is not approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAddress {
    /// The literal remote text.
    pub address: String,
    /// When a task first asked for it.
    pub first_seen: DateTime<Utc>,
}

/// What the file holds. Unknown fields are ignored, so a later version can
/// add some.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressRecord {
    /// The approved addresses, oldest approval first.
    #[serde(default)]
    pub approved: Vec<ApprovedAddress>,
    /// The pending addresses, oldest first.
    #[serde(default)]
    pub pending: Vec<PendingAddress>,
}

impl AddressRecord {
    fn is_approved(&self, address: &str) -> bool {
        self.approved.iter().any(|entry| entry.address == address)
    }
}

/// The approvals of one controller.
#[derive(Debug, Clone)]
pub struct AddressApprovals {
    file: PathBuf,
}

impl AddressApprovals {
    /// The approvals of the controller whose state is `paths`.
    pub fn of(paths: &ControllerStatePaths) -> Self {
        Self {
            file: paths.repository_addresses_file(),
        }
    }

    /// The file the approvals are kept in.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Everything approved and pending; empty when there is no file yet.
    pub fn list(&self) -> Result<AddressRecord, String> {
        self.read()
    }

    /// Whether `address`, as written, is approved.
    pub fn is_approved(&self, address: &str) -> Result<bool, String> {
        Ok(self.read()?.is_approved(address))
    }

    /// Of `addresses`, the ones not approved; those not yet pending are
    /// recorded as pending (only the newest [`PENDING_LIMIT`] are kept) and
    /// returned as `new`.
    pub fn record_pending(&self, addresses: &[String]) -> Result<Unapproved, String> {
        self.update(|record| {
            let mut unapproved = Unapproved::default();
            for address in addresses {
                if record.is_approved(address) || unapproved.all.contains(address) {
                    continue;
                }
                unapproved.all.push(address.clone());
                if !record.pending.iter().any(|entry| &entry.address == address) {
                    record.pending.push(PendingAddress {
                        address: address.clone(),
                        first_seen: Utc::now(),
                    });
                    unapproved.new.push(address.clone());
                }
            }
            let excess = record.pending.len().saturating_sub(PENDING_LIMIT);
            record.pending.drain(..excess);
            Ok(unapproved)
        })
    }

    /// Approves `address`: moves it from pending to approved, or adds it.
    /// Refuses an address the shared remote policy refuses, and an `https`
    /// address with a user-info part. Returns false when it was approved
    /// already.
    pub fn approve(&self, address: &str) -> Result<bool, String> {
        check_git_remote(address, &RemoteWording::APPROVED_ADDRESS)?;
        if let Some(problem) = approval_problem(address) {
            return Err(problem);
        }
        self.update(|record| {
            record.pending.retain(|entry| entry.address != address);
            if record.is_approved(address) {
                return Ok(false);
            }
            record.approved.push(ApprovedAddress {
                address: address.to_string(),
                approved_at: Utc::now(),
            });
            Ok(true)
        })
    }

    /// Withdraws the approval of `address`; false when it was not approved.
    /// A task's next launch from it waits again.
    pub fn withdraw(&self, address: &str) -> Result<bool, String> {
        self.update(|record| {
            let before = record.approved.len();
            record.approved.retain(|entry| entry.address != address);
            Ok(record.approved.len() != before)
        })
    }

    fn read(&self) -> Result<AddressRecord, String> {
        let file = &self.file;
        match fs::read(file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                format!(
                    "the repository address approvals in {} cannot be read: {error}",
                    file.display()
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(AddressRecord::default())
            }
            Err(error) => Err(format!("cannot read {}: {error}", file.display())),
        }
    }

    /// Reads the record, changes it with `change` and writes it back, all
    /// under the lock; nothing is written when `change` fails.
    fn update<T>(
        &self,
        change: impl FnOnce(&mut AddressRecord) -> Result<T, String>,
    ) -> Result<T, String> {
        if let Some(dir) = self.file.parent() {
            create_private_dir(dir)?;
        }
        let _lock = FileLock::exclusive(&self.file.with_extension("json.lock"))?;
        let mut record = self.read()?;
        let before = record.clone();
        let result = change(&mut record)?;
        if record != before {
            let text = serde_json::to_vec_pretty(&record)
                .map_err(|error| format!("cannot write the approvals: {error}"))?;
            write_atomically(&self.file, &text)?;
        }
        Ok(result)
    }
}

/// The addresses of a launch that are not approved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unapproved {
    /// Every unapproved address, in the order asked for.
    pub all: Vec<String>,
    /// Those first seen now.
    pub new: Vec<String>,
}

/// Why an `https` address with a user-info part (`user@` or
/// `user:password@`) is refused, without the user-info; `None` for any
/// other address. Such an address could hold a credential, and
/// `https://github.com@evil.example/…` could look like another host.
pub fn user_info_problem(address: &str) -> Option<String> {
    let rest = address.strip_prefix("https://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    // The text and the URL parser must both see no user information.
    let parsed_user_info = reqwest::Url::parse(address)
        .map(|url| !url.username().is_empty() || url.password().is_some())
        .unwrap_or(true);
    (rest[..authority_end].contains('@') || parsed_user_info).then(|| {
        format!(
            "the repository address '{}' carries user information before its host; an https:// \
             address with a user name or password is never approved or cloned in the approve \
             mode: a credential reaches git only as the task's git credential",
            without_credentials(address)
        )
    })
}

/// Why `address` cannot be approved, if it cannot: a person must read
/// exactly what they approve, so only printable ASCII is approvable (no
/// look-alike letters, no bidirectional or other format characters), and an
/// `https` address carries no user information.
pub fn approval_problem(address: &str) -> Option<String> {
    if !address.chars().all(|c| c.is_ascii_graphic()) {
        return Some(format!(
            "the repository address {} holds characters other than printable ASCII; such an \
             address is never approved or cloned in the approve mode, because a person cannot \
             be sure what they read",
            without_credentials(address).escape_default()
        ));
    }
    user_info_problem(address)
}

/// How a person sees where `address` leads: the transport, the host and
/// the port, parsed as git reads the text.
pub fn describe(address: &str) -> String {
    match check_git_remote(address, &RemoteWording::APPROVED_ADDRESS) {
        Ok(RemoteKind::Ssh { host, port }) => format!("SSH, host {host}, port {port}"),
        Ok(RemoteKind::Https) => match reqwest::Url::parse(address) {
            Ok(url) => format!(
                "https, host {}, port {}",
                url.host_str().unwrap_or("?"),
                url.port_or_known_default().unwrap_or(443)
            ),
            Err(_) => "https".to_string(),
        },
        Err(_) => "not an accepted remote".to_string(),
    }
}

/// `text` quoted for a POSIX shell.
pub fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))
}

/// Writes `contents` to `target` (mode 0600) through a temporary file
/// renamed over it.
fn write_atomically(target: &Path, contents: &[u8]) -> Result<(), String> {
    let temporary = target.with_extension(format!("{}.tmp", std::process::id()));
    let written = (|| {
        let _ = fs::remove_file(&temporary);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temporary, target)?;
        fs::set_permissions(target, fs::Permissions::from_mode(0o600))
    })();
    written.map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("cannot write {}: {error}", target.display())
    })
}

/// An exclusive `flock`, released when dropped.
struct FileLock(fs::File);

impl FileLock {
    fn exclusive(path: &Path) -> Result<Self, String> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        // SAFETY: the descriptor is open for as long as `file` lives.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(format!(
                "cannot lock {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // SAFETY: as above; closing the file would release it too.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "narsor-addresses-{}",
                uuid::Uuid::new_v4().simple()
            ));
            Self(dir)
        }

        fn approvals(&self) -> AddressApprovals {
            AddressApprovals::of(&ControllerStatePaths::new(&self.0))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const A: &str = "https://git.example.com/a.git";

    /// Covers R15: approvals survive a restart (a new store over the same
    /// directory), a withdrawn address is pending no more and approved no
    /// more, and the file is private.
    #[test]
    fn approvals_are_kept_on_disk_and_can_be_withdrawn() {
        let dir = Dir::new();
        let new = dir
            .approvals()
            .record_pending(&[A.into(), A.into()])
            .unwrap();
        assert_eq!(
            new.new,
            vec![A.to_string()],
            "a pending address is recorded once"
        );
        assert!(dir
            .approvals()
            .record_pending(&[A.into()])
            .unwrap()
            .new
            .is_empty());

        assert!(dir.approvals().approve(A).unwrap());
        let restarted = dir.approvals();
        let listed = restarted.list().unwrap();
        assert_eq!(listed.approved.len(), 1);
        assert!(
            listed.pending.is_empty(),
            "approving moves it out of pending"
        );
        assert!(restarted.is_approved(A).unwrap());
        assert_eq!(
            fs::metadata(restarted.file()).unwrap().permissions().mode() & 0o777,
            0o600
        );

        assert!(restarted.withdraw(A).unwrap());
        assert!(!dir.approvals().is_approved(A).unwrap());
        assert!(!dir.approvals().withdraw(A).unwrap());
    }

    #[test]
    fn only_the_newest_pending_addresses_are_kept() {
        let dir = Dir::new();
        let approvals = dir.approvals();
        let addresses: Vec<String> = (0..PENDING_LIMIT + 5)
            .map(|index| format!("https://git.example.com/{index}.git"))
            .collect();
        for address in &addresses {
            approvals
                .record_pending(std::slice::from_ref(address))
                .unwrap();
        }
        let pending = approvals.list().unwrap().pending;
        assert_eq!(pending.len(), PENDING_LIMIT);
        assert_eq!(pending[0].address, addresses[5], "the oldest went first");
        assert_eq!(pending.last().unwrap().address, *addresses.last().unwrap());
    }

    #[test]
    fn an_address_that_could_hold_a_credential_or_is_refused_is_never_approved() {
        let dir = Dir::new();
        for address in [
            "https://u:secret@git.example.com/a.git",
            "https://secret@git.example.com/a.git",
            "https://github.com@evil.example/a.git",
            "file:///home/me/repo",
            "HTTPS://git.example.com/a.git",
            "https:///u:secret@git.example.com/a.git",
            "https:///github.com@evil.example/a.git",
            "https://git.example.com/\u{202e}tig.a",
            "https://u:secret@git.example.com/\u{202e}a.git",
            "git@gіt.example.com:a.git",
        ] {
            let error = dir.approvals().approve(address).expect_err(address);
            assert!(!error.contains("secret"), "{error}");
        }
        assert!(!dir.approvals().file().exists());
    }

    #[test]
    fn a_record_with_unknown_fields_still_reads() {
        let dir = Dir::new();
        let approvals = dir.approvals();
        fs::create_dir_all(approvals.file().parent().unwrap()).unwrap();
        fs::write(
            approvals.file(),
            format!(
                r#"{{"approved":[{{"address":"{A}","approved_at":"2026-12-21T10:00:00Z","by":"me"}}],"later":1}}"#
            ),
        )
        .unwrap();
        assert!(approvals.is_approved(A).unwrap());
    }
}
