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
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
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
        let mut repositories = Vec::new();
        for repository in execution.workspace.repository_entries() {
            let path = PathBuf::from(&repository.path);
            if let Some(before) = fingerprint(&path).await {
                repositories.push(Watched {
                    name: repository.name,
                    path,
                    before,
                });
            }
        }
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
        let mut changed = Vec::new();
        for watched in &self.repositories {
            // A repository that can no longer be read is a change too.
            if fingerprint(&watched.path).await.as_ref() != Some(&watched.before) {
                changed.push(watched.name.as_str());
            }
        }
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
    let head = git(dir, &["rev-parse", "--verify", "-q", "HEAD"])
        .await
        // An empty repository has no HEAD yet; that is a state too.
        .unwrap_or_default();
    let refs = git(dir, &["for-each-ref", "--format=%(objectname) %(refname)"]).await?;
    let status = work_tree_state(dir).await?;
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
    use std::fmt::Write as _;
    use std::os::unix::fs::MetadataExt as _;

    let staged = git(dir, &["ls-files", "-z", "--stage"]).await?;
    let untracked = git(dir, &["ls-files", "-z", "--others", "--exclude-standard"]).await?;
    let mut state = staged.clone();
    let tracked = staged
        .split('\0')
        .filter_map(|entry| entry.split_once('\t').map(|(_, path)| path));
    let mut paths: Vec<&str> = tracked.chain(untracked.split('\0')).collect();
    paths.sort_unstable();
    paths.dedup();
    for path in paths.into_iter().filter(|path| !path.is_empty()) {
        match std::fs::symlink_metadata(dir.join(path)) {
            Ok(meta) => {
                let _ = write!(
                    state,
                    "\n{path}\0{}:{}:{}.{}",
                    meta.len(),
                    meta.mode(),
                    meta.mtime(),
                    meta.mtime_nsec()
                );
            }
            Err(_) => {
                let _ = write!(state, "\n{path}\0missing");
            }
        }
    }
    Some(state)
}

fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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
    for (index, (key, value)) in SAFE_CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    // Variables that move git to another repository or program.
    for (name, _) in
        std::env::vars_os().filter_map(|(name, value)| Some((name.to_str()?.to_string(), value)))
    {
        if name.starts_with("GIT_")
            && !matches!(name.as_str(), "GIT_TERMINAL_PROMPT" | "GIT_OPTIONAL_LOCKS")
            && !name.starts_with("GIT_CONFIG_")
        {
            command.env_remove(&name);
        }
    }
    command.env_remove("GIT_CONFIG_PARAMETERS");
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
