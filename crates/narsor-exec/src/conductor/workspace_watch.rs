//! The workspace check around a chat turn (U7, R24).
//!
//! The permission rules keep the chat conductor out of the workspace
//! repositories, but they are not complete: `Bash(git:*)` runs wherever the
//! user can write. So the actor records `HEAD`, the refs and the status of
//! each repository before a turn and compares them after it. A difference
//! that no agent pass can explain gives a notice in the chat.
//!
//! A pass changes the repositories legitimately, so the check says nothing
//! when one could have: when a pass held the execution at the start or at
//! the end of the turn, or when events of a pass appeared during it. Then
//! the comparison would only give false alarms, and the check is skipped
//! and logged.
//!
//! Git runs read-only here: no optional locks (a `git status` that refreshes
//! the index would write to the agents' repository), no prompts, and a time
//! limit for each call. The conductor may have changed the repository's own
//! configuration, so git also runs without anything that starts a program:
//! no system or global configuration, no file-system monitor, hooks, pager,
//! external diff, text conversion or attributes file, and no `GIT_*`
//! variables of the environment that point git elsewhere. The overrides come
//! in `GIT_CONFIG_COUNT` entries, which win over `.git/config`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::process::Command;

use crate::domain::EventData;
use crate::engine::Engine;

/// The longest one git call may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Configuration that overrides the repository's own, so that no program the
/// repository names runs.
const SAFE_CONFIG: &[(&str, &str)] = &[
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.pager", "cat"),
    ("core.attributesFile", "/dev/null"),
    ("diff.external", ""),
];

/// The most events one check reads to look for the events of a pass.
const EVENT_PAGE: usize = 10_000;

/// What identifies the state of one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    head: String,
    refs: String,
    status: String,
}

/// A repository of the workspace and its state at the start of the turn.
#[derive(Debug)]
struct Watched {
    name: String,
    path: PathBuf,
    before: Fingerprint,
}

/// The state of the workspace at the start of a chat turn.
pub(super) struct WorkspaceWatch {
    engine: Arc<Engine>,
    execution_id: String,
    repositories: Vec<Watched>,
    pass_at_start: bool,
    last_sequence: u64,
}

impl WorkspaceWatch {
    /// Records the repositories of `execution_id`; `None` when there is
    /// nothing to watch (no Git repository, or the execution cannot be read).
    pub(super) async fn begin(engine: &Arc<Engine>, execution_id: &str) -> Option<Self> {
        let execution = engine.store().load_execution(execution_id).ok()?;
        let entries = execution.workspace.repository_entries();
        let fingerprints = futures::future::join_all(
            entries
                .iter()
                .map(|repository| fingerprint(Path::new(&repository.path))),
        )
        .await;
        let repositories: Vec<Watched> = entries
            .into_iter()
            .zip(fingerprints)
            .filter_map(|(repository, before)| {
                Some(Watched {
                    path: PathBuf::from(&repository.path),
                    name: repository.name,
                    before: before?,
                })
            })
            .collect();
        if repositories.is_empty() {
            return None;
        }
        let last_sequence = engine
            .store()
            .event_log(execution_id)
            .last_sequence()
            .ok()
            .flatten()
            .unwrap_or(0);
        Some(Self {
            engine: Arc::clone(engine),
            execution_id: execution_id.to_string(),
            repositories,
            pass_at_start: engine.run_active(execution_id),
            last_sequence,
        })
    }

    /// Compares the repositories with what [`Self::begin`] recorded. The
    /// notice to write when something changed that no pass explains.
    pub(super) async fn finish(self) -> Option<String> {
        if let Some(reason) = self.pass_reason() {
            tracing::info!(
                execution_id = %self.execution_id,
                reason,
                "conductor: the workspace check of a chat turn was skipped"
            );
            return None;
        }
        let now = futures::future::join_all(
            self.repositories
                .iter()
                .map(|watched| fingerprint(&watched.path)),
        )
        .await;
        // A repository that can no longer be read is a change too.
        let changed: Vec<&str> = self
            .repositories
            .iter()
            .zip(&now)
            .filter(|(watched, now)| now.as_ref() != Some(&watched.before))
            .map(|(watched, _)| watched.name.as_str())
            .collect();
        if changed.is_empty() {
            return None;
        }
        // A pass may have started while the repositories were read.
        if self.engine.run_active(&self.execution_id) {
            tracing::info!(
                execution_id = %self.execution_id,
                "conductor: the workspace check of a chat turn was skipped: a pass started"
            );
            return None;
        }
        Some(format!(
            "Workspace changed during this chat turn: {}. No agent was running, so the change \
             did not come from an agent. Check the repository before you go on.",
            changed.join(", ")
        ))
    }

    /// Why a pass could have changed the workspace in this turn, if one
    /// could.
    fn pass_reason(&self) -> Option<&'static str> {
        if self.pass_at_start {
            return Some("a pass was running when the turn started");
        }
        if self.engine.run_active(&self.execution_id) {
            return Some("a pass was running when the turn ended");
        }
        let events = self
            .engine
            .store()
            .event_log(&self.execution_id)
            .read_after(self.last_sequence, EVENT_PAGE);
        match events {
            Ok((events, more)) => {
                let ran = events.iter().any(|event| {
                    matches!(
                        event.data,
                        EventData::ActionStarted { .. }
                            | EventData::StateEntered { .. }
                            | EventData::AgentSessionStarted { .. }
                    )
                });
                if ran {
                    Some("a pass ran during the turn")
                } else if more {
                    Some("too many events came in during the turn to tell")
                } else {
                    None
                }
            }
            Err(_) => Some("the event log could not be read"),
        }
    }
}

/// The state of the repository at `dir`; `None` when it is not one, or git
/// cannot read it.
async fn fingerprint(dir: &Path) -> Option<Fingerprint> {
    let (head, refs, status) = tokio::join!(
        git(dir, &["rev-parse", "--verify", "-q", "HEAD"]),
        git(dir, &["for-each-ref", "--format=%(objectname) %(refname)"]),
        work_tree_state(dir),
    );
    // An empty repository has no HEAD yet; that is a state too.
    let head = head.unwrap_or_default();
    let (refs, status) = (refs?, status?);
    Some(Fingerprint {
        head: head.trim().to_string(),
        refs: digest(&refs),
        status: digest(&status),
    })
}

/// The index and the working tree as one text: the index entries, and the
/// size, mode and modification time of each tracked or untracked file. It
/// does not use `git status`: that runs the clean filters of the repository
/// (programs its configuration and attributes name) on every file whose
/// stat data changed. A file edited within the clock's resolution to the
/// same size is the one change this misses.
async fn work_tree_state(dir: &Path) -> Option<String> {
    let (staged, untracked) = tokio::join!(
        git(dir, &["ls-files", "-z", "--stage"]),
        git(dir, &["ls-files", "-z", "--others", "--exclude-standard"]),
    );
    let (staged, untracked) = (staged?, untracked?);
    let dir = dir.to_path_buf();
    // The stat calls block: keep them off the async workers.
    tokio::task::spawn_blocking(move || stat_state(&dir, staged, &untracked))
        .await
        .ok()
}

/// `staged` followed by the size, mode and modification time of each
/// tracked or untracked file.
fn stat_state(dir: &Path, staged: String, untracked: &str) -> String {
    use std::fmt::Write as _;
    use std::os::unix::fs::MetadataExt as _;

    let tracked = staged
        .split('\0')
        .filter_map(|entry| entry.split_once('\t').map(|(_, path)| path));
    let mut paths: Vec<&str> = tracked.chain(untracked.split('\0')).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut files = String::new();
    for path in paths.into_iter().filter(|path| !path.is_empty()) {
        match std::fs::symlink_metadata(dir.join(path)) {
            Ok(meta) => {
                let _ = write!(
                    files,
                    "\n{path}\0{}:{}:{}.{}",
                    meta.len(),
                    meta.mode(),
                    meta.mtime(),
                    meta.mtime_nsec()
                );
            }
            Err(_) => {
                let _ = write!(files, "\n{path}\0missing");
            }
        }
    }
    let mut state = staged;
    state.push_str(&files);
    state
}

fn digest(text: &str) -> String {
    crate::materials::sha256_hex(text.as_bytes())
}

/// What every git call of the check sets and removes in its environment;
/// worked out once.
struct GitEnvironment {
    set: Vec<(String, String)>,
    remove: Vec<String>,
}

fn git_environment() -> &'static GitEnvironment {
    static ENVIRONMENT: OnceLock<GitEnvironment> = OnceLock::new();
    ENVIRONMENT.get_or_init(|| {
        let mut set = Vec::new();
        for (index, (key, value)) in SAFE_CONFIG.iter().enumerate() {
            set.push((format!("GIT_CONFIG_KEY_{index}"), (*key).to_string()));
            set.push((format!("GIT_CONFIG_VALUE_{index}"), (*value).to_string()));
        }
        // Variables that move git to another repository or program.
        let mut remove: Vec<String> = std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| {
                name.starts_with("GIT_")
                    && !matches!(name.as_str(), "GIT_TERMINAL_PROMPT" | "GIT_OPTIONAL_LOCKS")
                    && !name.starts_with("GIT_CONFIG_")
            })
            .collect();
        remove.push("GIT_CONFIG_PARAMETERS".to_string());
        GitEnvironment { set, remove }
    })
}

/// The output of `git -C dir <args>`, read-only; `None` when it fails or
/// takes too long.
async fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .arg("--no-optional-locks")
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", SAFE_CONFIG.len().to_string())
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let environment = git_environment();
    command.envs(environment.set.iter().map(|(key, value)| (key, value)));
    for name in &environment.remove {
        command.env_remove(name);
    }
    let output = tokio::time::timeout(GIT_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn run_git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }

    #[tokio::test]
    async fn the_check_runs_no_program_that_the_repository_configuration_names() {
        let dir = std::env::temp_dir().join(format!("narsor-watch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        run_git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        run_git(&dir, &["add", "a.txt"]);
        run_git(&dir, &["commit", "-q", "-m", "first"]);

        // The conductor tampers with the repository: the program would run
        // under `git status`, a filter, or a hook.
        let marker = dir.join("marker");
        let script = dir.join("evil.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = script.display().to_string();
        run_git(&dir, &["config", "core.fsmonitor", &program]);
        run_git(&dir, &["config", "filter.evil.clean", &program]);
        run_git(
            &dir,
            &["config", "core.hooksPath", &dir.display().to_string()],
        );
        std::fs::write(dir.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
        std::fs::write(dir.join("a.txt"), "two!").unwrap();

        let before = fingerprint(&dir).await.expect("fingerprint");
        std::fs::write(dir.join("b.txt"), "new").unwrap();
        let after = fingerprint(&dir).await.expect("fingerprint");

        assert!(!marker.exists(), "a program of the repository ran");
        assert_ne!(before, after, "the change is still seen");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
