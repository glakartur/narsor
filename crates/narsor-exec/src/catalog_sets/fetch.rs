//! The fetch of a shared catalog set: a shallow fetch of one ref into a
//! temporary folder, behind the [`SetFetcher`] trait.
//!
//! [`GitSetFetcher`] runs `git` with none of the server user's own git setup
//! ([`GitAccess::PinnedOnly`]): no global or system configuration, no SSH
//! agent or askpass helper, `https` only and no redirect. The fetch secret
//! reaches git only through the one-shot credential helper on a file path,
//! never as an argument or a variable. The URL must be `https://` and must
//! not name this machine or its private network.
//!
//! Each git command ends within a time limit, and the size of the temporary
//! folder is checked every second while git runs: above the size limit git
//! is stopped, so a large repository cannot fill the server volume before
//! the copy limits apply. No message carries the credentials of the URL.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use narsor_shared::git::{check_https_remote, without_credentials, RemoteWording};
use thiserror::Error;

use crate::workspace::bounded_run::{run_bounded, Stopped, Watch, MAX_OUTPUT_BYTES};
use crate::workspace::provisioner::{
    check_ref, check_remote, git_command, pinned_credential_args, pinned_credential_helper,
    redact_credentials, GitAccess, WorkspaceError,
};

/// The time limit of each git command of a fetch.
pub const DEFAULT_COMMAND_LIMIT: Duration = Duration::from_secs(120);

/// The most the temporary folder of a fetch may hold: 100 MiB.
pub const DEFAULT_SIZE_LIMIT: u64 = 100 * MIB;

const MIB: u64 = 1024 * 1024;

/// How often the size of the temporary folder is checked while git runs.
const SIZE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Why a fetch did not give a commit. No message carries credentials.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FetchError {
    /// The URL or the ref is not one this server fetches; git did not run.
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
    /// The temporary folder passed the size limit and git was stopped.
    #[error("the fetched repository is larger than {} MiB; the fetch was stopped", .limit / MIB)]
    TooLarge {
        /// The size limit in bytes.
        limit: u64,
    },
    /// Git ran and failed, or could not be run.
    #[error("{0}")]
    Failed(String),
}

/// Fetches one commit of a set repository into a folder.
pub trait SetFetcher: Send + Sync {
    /// Fetches `git_ref` (`None`: the default branch) of `url` into the
    /// empty folder `target` and checks it out. `credential_file` holds the
    /// fetch token. Returns the full id of the commit that is checked out.
    fn fetch(
        &self,
        url: &str,
        git_ref: Option<&str>,
        credential_file: Option<&Path>,
        target: &Path,
    ) -> Result<String, FetchError>;
}

/// The URLs a [`GitSetFetcher`] fetches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemotePolicy {
    /// Only an `https://` URL that names a host beyond this machine and its
    /// private network. The policy of a server.
    HttpsOnly,
    /// Also a path on this disk, for tests against a local bare repository.
    /// Git still runs with none of the user's own git setup.
    LocalPathsForTests,
}

/// The [`SetFetcher`] that runs `git`.
#[derive(Debug, Clone)]
pub struct GitSetFetcher {
    home: PathBuf,
    policy: RemotePolicy,
    command_limit: Duration,
    size_limit: u64,
}

impl GitSetFetcher {
    /// A fetcher for a server: `https` URLs to external hosts only. `home`
    /// is the HOME git runs with, a folder that holds nothing of the user's;
    /// it is made when missing.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            policy: RemotePolicy::HttpsOnly,
            command_limit: DEFAULT_COMMAND_LIMIT,
            size_limit: DEFAULT_SIZE_LIMIT,
        }
    }

    /// A fetcher that also reads a repository at a path on this disk, for
    /// tests. Never use it for a server.
    pub fn for_local_tests(home: impl Into<PathBuf>) -> Self {
        Self {
            policy: RemotePolicy::LocalPathsForTests,
            ..Self::new(home)
        }
    }

    /// The same fetcher with another size limit of the temporary folder.
    pub fn with_size_limit(mut self, bytes: u64) -> Self {
        self.size_limit = bytes;
        self
    }

    /// The same fetcher with another time limit of each git command.
    pub fn with_command_limit(mut self, limit: Duration) -> Self {
        self.command_limit = limit;
        self
    }

    fn check(&self, url: &str, git_ref: Option<&str>) -> Result<(), FetchError> {
        check_remote("", url).map_err(refusal)?;
        if self.policy == RemotePolicy::HttpsOnly {
            check_https_remote(url, &RemoteWording::CATALOG_SET).map_err(FetchError::Refused)?;
        }
        if let Some(git_ref) = git_ref {
            check_ref("", git_ref).map_err(refusal)?;
        }
        Ok(())
    }

    fn command(&self, target: &Path, args: &[&str]) -> Command {
        let target = target.to_string_lossy();
        let mut all = vec!["-C", target.as_ref()];
        all.extend_from_slice(args);
        let mut command = git_command(
            &all,
            &GitAccess::PinnedOnly {
                home: self.home.clone(),
            },
        );
        // English messages, whatever the server's locale.
        command.env("LC_ALL", "C");
        if self.policy == RemotePolicy::LocalPathsForTests {
            command.env("GIT_ALLOW_PROTOCOL", "file");
        }
        command
    }

    /// Runs one git command in `target` within the limits; its stdout.
    fn run(
        &self,
        step: &'static str,
        target: &Path,
        args: &[&str],
        url: &str,
    ) -> Result<String, FetchError> {
        let limit = self.size_limit;
        let mut over_limit = || (folder_size(target) > limit).then(String::new);
        let watch = Watch {
            every: SIZE_CHECK_INTERVAL,
            check: &mut over_limit,
        };
        let finished = run_bounded(self.command(target, args), self.command_limit, Some(watch))
            .map_err(|stopped| match stopped {
                Stopped::TimedOut => FetchError::TimedOut {
                    step,
                    limit: self.command_limit,
                },
                Stopped::Watch(_) => FetchError::TooLarge { limit },
                Stopped::Spawn(error) => FetchError::Failed(format!("could not run git: {error}")),
                Stopped::Wait(error) => {
                    FetchError::Failed(format!("could not wait for git: {error}"))
                }
            })?;
        // A command can end between two checks with the folder already
        // too large.
        if folder_size(target) > limit {
            return Err(FetchError::TooLarge { limit });
        }
        if !finished.success {
            let said = finished.stderr.trim();
            let reason = if said.is_empty() {
                match finished.code {
                    Some(code) => format!("git {step} exited with status {code}"),
                    None => format!("git {step} was stopped by a signal"),
                }
            } else {
                format!("git {step} failed: {said}")
            };
            return Err(FetchError::Failed(clean(&reason, url)));
        }
        Ok(finished.stdout.trim().to_string())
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
        self.check(url, git_ref)?;
        let helper = credential_file
            .map(pinned_credential_helper)
            .transpose()
            .map_err(|error| FetchError::Refused(format!("the fetch secret: {error}")))?;
        fs::create_dir_all(&self.home).map_err(|error| {
            FetchError::Failed(format!(
                "could not make the git home '{}': {error}",
                self.home.display()
            ))
        })?;

        self.run("init", target, &["init", "--quiet"], url)?;

        let wanted = git_ref.unwrap_or("HEAD");
        let mut fetch: Vec<&str> = Vec::new();
        if let Some(helper) = &helper {
            fetch.extend(pinned_credential_args(helper));
        }
        fetch.extend([
            "fetch",
            "--depth",
            "1",
            "--no-tags",
            "--quiet",
            "--",
            url,
            wanted,
        ]);
        self.run("fetch", target, &fetch, url)
            .map_err(|error| with_commit_advice(error, git_ref))?;

        // A pack is compressed: a small fetch can expand to far more than
        // the limit at checkout, faster than the size watch sees it. The
        // tree's own sizes are known before anything is written.
        let tree = self.run(
            "ls-tree",
            target,
            &["ls-tree", "-r", "-l", "FETCH_HEAD"],
            url,
        )?;
        // The runner reads at most `MAX_OUTPUT_BYTES` of a stream: a listing
        // that long may be cut and is refused rather than counted short.
        let (entries, bytes) = tree_size(&tree);
        if tree.len() as u64 >= MAX_OUTPUT_BYTES - LISTING_MARGIN
            || entries > MAX_TREE_ENTRIES
            || folder_size(target).saturating_add(bytes) > self.size_limit
        {
            return Err(FetchError::TooLarge {
                limit: self.size_limit,
            });
        }

        self.run(
            "checkout",
            target,
            &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
            url,
        )?;
        self.run("rev-parse", target, &["rev-parse", "HEAD"], url)
    }
}

/// The most entries a fetched tree may have; more is refused before
/// checkout, as a tree too large.
const MAX_TREE_ENTRIES: usize = 20_000;

/// How close to the output cap a tree listing may come before it counts
/// as cut: more than one listing line.
const LISTING_MARGIN: u64 = 8 * 1024;

/// The number of entries and the sum of the blob sizes in the output of
/// `git ls-tree -r -l` (`<mode> <type> <object> <size>\t<path>`). Entries
/// without a size (a submodule) count as entries only.
fn tree_size(listing: &str) -> (usize, u64) {
    listing
        .lines()
        .filter_map(|line| line.split('\t').next())
        .fold((0, 0), |(entries, bytes), head| {
            let size = head
                .split_whitespace()
                .nth(3)
                .and_then(|size| size.parse::<u64>().ok())
                .unwrap_or(0);
            (entries + 1, bytes.saturating_add(size))
        })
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

/// `text` without the credentials of `url` or of any other URL in it.
fn clean(text: &str, url: &str) -> String {
    redact_credentials(&text.replace(url, &without_credentials(url)))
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

/// The bytes of the regular files under `dir`; what cannot be read counts
/// as nothing (git creates and removes files while this runs).
fn folder_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.path().symlink_metadata() else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total += metadata.len();
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tree_size_sums_blobs_and_counts_every_entry() {
        let listing = "100644 blob 1111111111111111111111111111111111111111    2097152\tflows/large.bin\n\
                       100755 blob 2222222222222222222222222222222222222222         12\tcheck sh.sh\n\
                       160000 commit 3333333333333333333333333333333333333333       -\tvendor/lib\n";

        assert_eq!(tree_size(listing), (3, 2_097_164));
        assert_eq!(tree_size(""), (0, 0));
    }
}
