//! The slot-release policy's triggers (D62, R1-R7, R17): a task whose work
//! ended, waits for its owner, or waits for its harness's usage limit to
//! reset, gives its slot back to the queue.
//!
//! The control plane records a deadline on the task when a runner snapshot
//! shows such a state (see
//! [`crate::orchestration::ControlPlane::record_runner_snapshot_with`]); this
//! module only acts on it. A final execution state (completed, cancelled)
//! and a wait for the usage limit are due at once, so the snapshot's own
//! request frees the slot; a transient one (input needed, failed) is due
//! after the configured wait, which the periodic pass finds, also after a
//! restart of the daemon. A read of the task's details moves the deadline
//! later.
//!
//! Freeing a slot is the owner's pause, issued by the policy
//! ([`crate::orchestration::ControlPlane::release_slot`]): the runner stops
//! at a safe point, the controller removes the compute, and the report of
//! that safe point already re-runs admission.

use std::time::Duration;

use crate::config::settings::{
    DEFAULT_SLOT_READER_IDLE_SECS, DEFAULT_SLOT_RELEASE_GRACE_SECS,
    DEFAULT_SLOT_RELEASE_READ_EXTENSION_SECS, DEFAULT_USAGE_WAIT_MARGIN_SECS,
    DEFAULT_USAGE_WAIT_RETRY_SECS,
};
use crate::config::{Resolved, SettingKey};
use crate::controller_protocol::service::{chrono_duration, ProtocolService};
use crate::domain::TaskId;
use crate::orchestration::{OrchestrationError, RunnerState, TaskRecord};

/// The periods that decide when a slot is freed, and when a task that
/// waits for a usage limit is resumed: the server settings
/// `server.slot_release_grace_secs`, `server.slot_release_read_extension_secs`,
/// `server.slot_reader_idle_secs`, `server.usage_wait_retry_secs` and
/// `server.usage_wait_margin_secs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotReleaseTimings {
    /// Wait before a task in a transient state frees its slot.
    pub grace: Duration,
    /// Time a read of the task's details adds to that wait.
    pub read_extension: Duration,
    /// Idle time after which a reader no longer extends the wait.
    pub reader_idle: Duration,
    /// Wait after a usage-limit report without a reset time before the
    /// task is resumed to try again.
    pub usage_wait_retry: Duration,
    /// Safety margin after a reported usage-limit reset.
    pub usage_wait_margin: Duration,
}

impl SlotReleaseTimings {
    /// The periods the server configuration sets.
    pub fn from_config(config: &Resolved) -> Self {
        let period = |setting| Duration::from_secs(config.slot_period_secs(setting));
        Self {
            grace: period(SettingKey::SlotReleaseGrace),
            read_extension: period(SettingKey::SlotReleaseReadExtension),
            reader_idle: period(SettingKey::SlotReaderIdle),
            usage_wait_retry: period(SettingKey::UsageWaitRetry),
            usage_wait_margin: period(SettingKey::UsageWaitMargin),
        }
    }
}

impl Default for SlotReleaseTimings {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(DEFAULT_SLOT_RELEASE_GRACE_SECS),
            read_extension: Duration::from_secs(DEFAULT_SLOT_RELEASE_READ_EXTENSION_SECS),
            reader_idle: Duration::from_secs(DEFAULT_SLOT_READER_IDLE_SECS),
            usage_wait_retry: Duration::from_secs(DEFAULT_USAGE_WAIT_RETRY_SECS),
            usage_wait_margin: Duration::from_secs(DEFAULT_USAGE_WAIT_MARGIN_SECS),
        }
    }
}

/// What one pass of the slot-release policy did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotReleasePass {
    /// Tasks whose slot this pass freed (a replayed receipt is not counted).
    pub released: Vec<TaskId>,
    /// Tasks whose missing deadline this pass planned.
    pub scheduled: Vec<TaskId>,
}

impl ProtocolService {
    /// Frees the slot of every running task whose deadline came, and plans
    /// the deadline of one that has none yet.
    ///
    /// The second part is the self-repair: a runner that reported a
    /// final or transient state while still provisioning, or a record from
    /// before the policy existed, has no deadline, and nothing else would
    /// ever set it. The periods are the service's
    /// ([`super::super::ProtocolConfig::slot_release_timings`]).
    /// Failures are logged; the next pass retries.
    pub fn slot_release_pass(&self) -> SlotReleasePass {
        if !self.config.slot_release {
            return SlotReleasePass::default();
        }
        let tasks = match self.control.list_tasks() {
            Ok(tasks) => tasks,
            Err(error) => {
                tracing::warn!(%error, "slot release: cannot list tasks");
                return SlotReleasePass::default();
            }
        };
        let mut pass = SlotReleasePass::default();
        let mut ended_hold = false;
        for task in &tasks {
            if !task.slot_hold_expired(self.control.now()) {
                continue;
            }
            match self.control.end_slot_hold(&task.task_id) {
                Ok(Some(_)) => {
                    ended_hold = true;
                    pass.released.push(task.task_id.clone());
                    self.notify(&task.task_id);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(task = %task.task_id, %error, "slot release: cannot end the hold of a stopped task");
                }
            }
        }
        if ended_hold {
            // A freed slot can admit queued work.
            self.reschedule();
        }
        for task in tasks {
            if task.runner_state != RunnerState::Running || task.slot_release_class().is_none() {
                continue;
            }
            let mut task = task;
            if task.slot_release_due_at.is_none() {
                let grace = self.slot_release_timings().grace;
                match self
                    .control
                    .arm_slot_release(&task.task_id, chrono_duration(grace))
                {
                    Ok(Some(armed)) => {
                        pass.scheduled.push(task.task_id.clone());
                        self.notify(&task.task_id);
                        task = armed;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(task = %task.task_id, %error, "slot release: cannot plan the deadline");
                        continue;
                    }
                }
            }
            if self.release_slot_if_due(&task) {
                pass.released.push(task.task_id.clone());
            }
        }
        pass
    }

    /// Frees the task's slot if its deadline came; true when this call did.
    ///
    /// The trigger after a runner snapshot and the periodic pass both call
    /// it, so a task is released by whichever sees it first, and the
    /// command's key (one per run) makes the other a replay.
    pub(crate) fn release_slot_if_due(&self, task: &TaskRecord) -> bool {
        if !self.config.slot_release || !task.slot_release_due(self.control.now()) {
            return false;
        }
        match self.control.release_slot(&task.task_id, task.generation) {
            Ok(outcome) if outcome.replayed => false,
            Ok(_) => {
                tracing::info!(task = %task.task_id, "slot release: asked the runner to stop");
                self.notify(&task.task_id);
                true
            }
            // The owner (or the other trigger) acted first: a pause already
            // waits for its safe point, or the task moved on.
            Err(
                error @ (OrchestrationError::StaleGeneration { .. }
                | OrchestrationError::IllegalCommand { .. }),
            ) => {
                tracing::debug!(task = %task.task_id, %error, "slot release: overtaken");
                false
            }
            Err(error) => {
                tracing::warn!(task = %task.task_id, %error, "slot release: could not stop the task");
                false
            }
        }
    }

    /// A read of the task's details: moves a transient task's deadline later
    /// (R7). Writes only when the deadline moves by more than the threshold,
    /// so a client that refreshes often does not write the record each time.
    pub(crate) fn note_details_read(&self, task: &TaskRecord) {
        let Some(due_at) = task.slot_release_waiting() else {
            return;
        };
        let extension = chrono_duration(self.slot_release_timings().read_extension);
        // The cheap test on the record just read; the mutation tests again
        // under the task's lock.
        if self.control.now() + extension - due_at
            <= crate::orchestration::slot_release_extension_threshold()
        {
            return;
        }
        match self.control.extend_slot_release(&task.task_id, extension) {
            Ok(true) => self.notify(&task.task_id),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(task = %task.task_id, %error, "slot release: cannot extend the wait");
            }
        }
    }

    /// The slot-release and usage-wait periods in force.
    pub(crate) fn slot_release_timings(&self) -> SlotReleaseTimings {
        self.config.slot_release_timings
    }
}
