//! The result of a `profile` step: `executions/{id}/step-profile.json`.
//!
//! A `profile` step proposes a model and an effort for other steps. The engine
//! validates and clamps the proposal, then stores it here; every attempt of an
//! agent step reads it back when it starts. The file belongs to the engine,
//! not to the conductor, and it survives a restart of the runner.
//!
//! Each run of a `profile` step replaces the whole file: an entry that the
//! latest run does not name is gone. See
//! [`ExecutionStore::write_step_profile`](super::ExecutionStore::write_step_profile)
//! and [`ExecutionStore::read_step_profile`](super::ExecutionStore::read_step_profile).
//!
//! ```json
//! {
//!   "version": 1,
//!   "entries": [
//!     {
//!       "step_id": "implement",
//!       "model": "large",
//!       "effort": "high",
//!       "rationale": "Touches the scheduler and its locking.",
//!       "requested_model": "max",
//!       "requested_effort": "high",
//!       "profiled_by": "profile",
//!       "decided_at": "2026-11-11T10:00:00Z"
//!     }
//!   ]
//! }
//! ```

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use narsor_model::domain::profile::Setting;

/// The version of `step-profile.json` this binary writes and reads.
pub const STEP_PROFILE_VERSION: u32 = 1;

/// The `profiled_by` value of an entry that the conductor stored for the
/// owner. A `profile` step that writes its result keeps these entries for the
/// steps it does not name.
pub const PROFILED_BY_CONDUCTOR: &str = "conductor";

/// The largest `step-profile.json` the engine reads, in bytes. A larger file
/// is a read error, which the caller treats as "no profile".
pub const MAX_STEP_PROFILE_BYTES: u64 = 256 * 1024;

/// What a `profile` step decided for one step, with the reason.
///
/// `model` and `effort` are the values the step starts on, already clamped to
/// its ceiling. `None` means "keep the step's default from the workflow": the
/// profiling agent did not name a value, or named the default. They are the
/// same shape as the [`Setting`] that `step_profile::resolve` takes; see
/// [`Self::setting`].
///
/// `requested_model` and `requested_effort` are what the agent asked for
/// before the clamp. They are equal to `model` and `effort` when the clamp
/// changed nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepProfileEntry {
    /// The step the entry is for.
    pub step_id: String,
    /// The model tier the step starts on; `None` keeps the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort the step starts on; `None` keeps the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Why, in the profiling agent's words.
    #[serde(default)]
    pub rationale: String,
    /// The model tier the agent asked for, before the clamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// The effort the agent asked for, before the clamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_effort: Option<String>,
    /// The `profile` step that made the decision.
    pub profiled_by: String,
    /// When the decision was made.
    pub decided_at: DateTime<Utc>,
}

impl StepProfileEntry {
    /// The model and effort the step starts on.
    pub fn setting(&self) -> Setting {
        Setting::new(self.model.as_deref(), self.effort.as_deref())
    }
}

/// The content of `step-profile.json`. A missing file reads as the empty
/// result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepProfileResult {
    /// The format of the file; see [`STEP_PROFILE_VERSION`].
    pub version: u32,
    /// The entries, in the order the profiling agent gave them.
    #[serde(default)]
    pub entries: Vec<StepProfileEntry>,
}

impl Default for StepProfileResult {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl StepProfileResult {
    /// A result of the current version with `entries`.
    pub fn new(entries: Vec<StepProfileEntry>) -> Self {
        Self {
            version: STEP_PROFILE_VERSION,
            entries,
        }
    }

    /// The entries of `profile_step`'s own result `entries`, plus the entries
    /// of this result that the conductor stored for steps `entries` does not
    /// name. For a step that `entries` names, the newer entry wins.
    pub fn merged_with_profile_result(
        &self,
        entries: &[StepProfileEntry],
    ) -> Vec<StepProfileEntry> {
        let kept = self.entries.iter().filter(|old| {
            old.profiled_by == PROFILED_BY_CONDUCTOR
                && !entries.iter().any(|new| new.step_id == old.step_id)
        });
        entries.iter().chain(kept).cloned().collect()
    }

    /// The first entry for `step_id`, if there is one.
    pub fn lookup(&self, step_id: &str) -> Option<&StepProfileEntry> {
        self.entries.iter().find(|entry| entry.step_id == step_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(step: &str, by: &str) -> StepProfileEntry {
        StepProfileEntry {
            step_id: step.to_string(),
            model: Some("large".to_string()),
            effort: None,
            rationale: String::new(),
            requested_model: None,
            requested_effort: None,
            profiled_by: by.to_string(),
            decided_at: Utc::now(),
        }
    }

    #[test]
    fn a_profile_result_keeps_only_conductor_entries_it_does_not_name() {
        let stored = StepProfileResult::new(vec![
            entry("review", PROFILED_BY_CONDUCTOR),
            entry("work", PROFILED_BY_CONDUCTOR),
            entry("build", "profile"),
        ]);

        let merged = stored.merged_with_profile_result(&[entry("work", "profile")]);

        let seen: Vec<_> = merged
            .iter()
            .map(|e| (e.step_id.as_str(), e.profiled_by.as_str()))
            .collect();
        assert_eq!(seen, [("work", "profile"), ("review", "conductor")]);
    }
}
