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
//! the index would write to the agents' repository), no file-system monitor,
//! no prompts, and a time limit for each call.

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
    let status = git(
        dir,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .await?;
    Some(Fingerprint {
        head: head.trim().to_string(),
        refs: digest(&refs),
        status: digest(&status),
    })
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
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}
