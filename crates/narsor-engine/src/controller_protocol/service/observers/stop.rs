//! The end of the script runs of a gate its owner stopped.
//!
//! *Stop* holds the watched gate ([`TaskRecord::gate_stopped`]): no script
//! of it starts, and the ones in progress end here at once.
//!
//! ```text
//! run ended   its slot of the pair's record cleared, its token spent, no
//!             error file, no attempt counted, no failure counted: a script
//!             still to run (an `in` one) runs again after the resume
//! worker      learns it from its long-poll for the end of the run
//!             (see [`super::claim_wait`]) and kills the script
//! ```
//!
//! The stop writes the task first and looks for runs then; a claim saves
//! its run first and reads the task then ([`ProtocolService::save_claimed_run`]).
//! So one of the two sees the other. The periodic pass repeats the look for
//! a server that ended in between.
//!
//! [`TaskRecord::gate_stopped`]: crate::orchestration::TaskRecord::gate_stopped

use chrono::{DateTime, Utc};

use super::schedule::{round_waits_from, skip_passed_tick};
use crate::automations::HookPhase;
use crate::controller_protocol::service::ProtocolService;
use crate::domain::TaskId;
use crate::observers::{
    ActiveRun, AutomationKey, AutomationLock, AutomationRecord, ObserverError, RunEntry,
};

impl ProtocolService {
    /// Ends the runs in progress of `task` when its owner stopped its gate.
    pub(crate) fn end_runs_of_stopped_task(&self, task: &TaskId) {
        // Most tasks wait at no watched gate: no run can be theirs.
        if self
            .control
            .task(task)
            .is_ok_and(|task| task.watched_gate.is_none())
        {
            return;
        }
        match self.observers.list_readable() {
            Ok(records) => self.end_runs_of_stopped_gates(&records),
            Err(error) => {
                tracing::warn!(%error, "automations: cannot list the runs of a stopped gate");
            }
        }
    }

    /// Ends the runs in progress in `records` for gates their owner stopped.
    /// A failure is logged; the periodic pass tries again.
    pub(super) fn end_runs_of_stopped_gates<'a>(
        &self,
        records: impl IntoIterator<Item = &'a AutomationRecord>,
    ) {
        let mut ended = false;
        for record in records {
            for active in record.runs_in_progress() {
                // Before the pair's lock: nearly always it is not stopped.
                let stopped = active
                    .entry
                    .as_ref()
                    .is_some_and(|entry| self.runs_for_stopped_gate(entry));
                if !stopped {
                    continue;
                }
                match self.end_run_if_stopped(&record.key, active) {
                    Ok(done) => ended |= done,
                    Err(error) => {
                        tracing::warn!(pair = %record.key, %error, "automations: cannot end the run of a stopped gate");
                    }
                }
            }
        }
        if ended {
            // The pairs are free again, and the worker waits for the end.
            self.wake_observer_claims();
        }
    }

    /// Ends the run `seen` of the pair `key` when its gate is stopped,
    /// under the pair's lock. Whether it did.
    fn end_run_if_stopped(
        &self,
        key: &AutomationKey,
        seen: &ActiveRun,
    ) -> Result<bool, ObserverError> {
        // Read before the pair's lock: the catalogue is not the pair's.
        let schedule = (seen.phase == HookPhase::Check)
            .then(|| self.queue_schedule(&key.queue))
            .flatten();
        let lock = self.observers.lock(key)?;
        let Some(mut record) = self.observers.load(key)? else {
            return Ok(false);
        };
        let Some(active) = record.run_in_progress(seen.sequence).cloned() else {
            return Ok(false);
        };
        let now = self.control.now();
        if active.phase == HookPhase::Check {
            skip_passed_tick(&mut record, schedule.as_ref(), now);
        }
        self.withdraw_if_stopped(&lock, &mut record, &active, now)
    }

    /// Saves the run `active` a claim starts in its slot of `record` (its
    /// lock held), and takes it off again when the task's owner stopped its
    /// gate meanwhile. In this order, so a stop sees the run or the claim
    /// sees the stop. Whether the run starts.
    pub(super) fn save_claimed_run(
        &self,
        lock: &AutomationLock,
        record: &mut AutomationRecord,
        active: ActiveRun,
        now: DateTime<Utc>,
    ) -> Result<bool, ObserverError> {
        match active.phase {
            HookPhase::Check => record.active_run = Some(active.clone()),
            HookPhase::In | HookPhase::Out => record.active_hook = Some(active.clone()),
        }
        self.observers.save(lock, record, now)?;
        Ok(!self.withdraw_if_stopped(lock, record, &active, now)?)
    }

    /// Takes the run `active` off `record` (its lock held) and saves it,
    /// when the task's owner stopped the gate it runs for. Whether it did.
    fn withdraw_if_stopped(
        &self,
        lock: &AutomationLock,
        record: &mut AutomationRecord,
        active: &ActiveRun,
        now: DateTime<Utc>,
    ) -> Result<bool, ObserverError> {
        let Some(entry) = active
            .entry
            .as_ref()
            .filter(|entry| self.runs_for_stopped_gate(entry))
        else {
            return Ok(false);
        };
        match active.phase {
            HookPhase::Check => record.active_run = None,
            HookPhase::In | HookPhase::Out => record.active_hook = None,
        }
        record.entry_last_runs.insert(entry.entry_id.clone(), now);
        round_waits_from(record, now);
        self.observers.save(lock, record, now)?;
        tracing::info!(run = %active.run_id(&record.key), task = %entry.task_id, episode = %entry.episode, "automations: the owner stopped the task; the run of its gate ended");
        Ok(true)
    }

    /// Whether the gate `entry` was run for is held by its owner's stop. A
    /// task that cannot be read is not known to be.
    fn runs_for_stopped_gate(&self, entry: &RunEntry) -> bool {
        self.control
            .task(&entry.task_id)
            .is_ok_and(|task| task.gate_stopped(&entry.episode))
    }
}
