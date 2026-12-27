//! Whether the instance may sleep, and until when (the gateway's
//! `GET /internal/v1/sleep-status`).
//!
//! Every timer of the control plane is a field of a record, so the verdict
//! reads the same fields the periodic passes act on: a task that holds a
//! slot, waits with the owner's work for its runner (a paused task whose
//! only work is the kept exit of its gate waits for a person instead) or
//! has a live read-only runner keeps the instance busy; otherwise each task
//! and each automation pair names the earliest time something becomes due,
//! and the instance is idle until the earliest of them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use chrono::{DateTime, Utc};

use super::observers::catalog_pairs;
use super::ProtocolService;
use crate::catalogue::CatalogueSnapshot;
use crate::domain::TaskId;
use crate::observers::{AutomationKey, AutomationRecord, AutomationState, ObserverMode};
use crate::orchestration::{GateHookStatus, RunnerState, TaskRecord};

/// Whether the instance may sleep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SleepVerdict {
    /// Something runs or waits for a runner: it must stay awake.
    Busy(BusyReason),
    /// Nothing runs; the earliest timer is due at `until` (`None`: no
    /// timer at all).
    Idle { until: Option<DateTime<Utc>> },
}

/// Why the instance must stay awake, for the server's debug log only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusyReason {
    /// The task holds a slot.
    SlotHeld(TaskId),
    /// The owner's answer or command waits for the task's runner. A kept
    /// gate exit of a paused task does not count.
    OwnerWork(TaskId),
    /// A read-only runner of the task is alive.
    Reader(TaskId),
    /// A run of the automation pair is claimed or running.
    ObserverRun(AutomationKey),
    /// A record could not be read: the verdict cannot be trusted.
    Unreadable(String),
}

impl fmt::Display for BusyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SlotHeld(task) => write!(f, "task {task} holds a slot"),
            Self::OwnerWork(task) => write!(f, "owner work of task {task} waits for its runner"),
            Self::Reader(task) => write!(f, "a read-only runner of task {task} is alive"),
            Self::ObserverRun(key) => write!(f, "a run of {key} is in progress"),
            Self::Unreadable(error) => write!(f, "the state cannot be read: {error}"),
        }
    }
}

/// What one record contributes to the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Activity {
    Busy(BusyReason),
    Due(Option<DateTime<Utc>>),
}

/// What `task` contributes. `hooks`: whether its gate entry and exit
/// scripts can run at all (the observer worker is enabled).
fn task_activity(task: &TaskRecord, now: DateTime<Utc>, hooks: bool) -> Activity {
    if task.runner_state == RunnerState::Archived {
        return Activity::Due(None);
    }
    if task.holds_capacity() && task.runner_state != RunnerState::Stopped {
        return Activity::Busy(BusyReason::SlotHeld(task.task_id.clone()));
    }
    if task.runner_state == RunnerState::Queued {
        // Waiting for a slot: the next admission pass may start it, so
        // the instance must not sleep with work waiting.
        return Activity::Due(Some(now));
    }
    if task.owner_work_pending() && !task.only_kept_exit_pending() {
        return Activity::Busy(BusyReason::OwnerWork(task.task_id.clone()));
    }
    if task.reader_lease_active(now) {
        return Activity::Busy(BusyReason::Reader(task.task_id.clone()));
    }
    let slot_hold = task.slot_hold_until.filter(|_| task.holds_stopped_slot());
    let usage = task.usage_wait.as_ref().map(|wait| wait.resume_at);
    let resume = task.resume.next_attempt_at;
    let stale_lease = task
        .reader_lease
        .as_ref()
        .filter(|_| task.reader_lease_stale(now))
        .map(|lease| lease.until);
    // The scripts of a gate the owner stopped wait for the owner.
    let watched = task
        .watched_gate
        .iter()
        .filter(|gate| !task.gate_stopped(&gate.episode));
    let gates = watched.chain(&task.exiting_gates);
    let gate_hooks = gates
        .filter(|_| hooks)
        .filter_map(|gate| gate.automation.as_ref())
        .flat_map(|automation| &automation.hooks)
        .filter(|hook| hook.status == GateHookStatus::Pending)
        .filter_map(|hook| match hook.next_attempt_at() {
            Some(at) => Some(at),
            None if hook.waiting_for.is_none() => Some(now),
            None => None,
        });
    let due = [slot_hold, usage, resume, stale_lease]
        .into_iter()
        .flatten()
        .chain(gate_hooks)
        .min();
    Activity::Due(due)
}

/// What one automation pair contributes: its record (none before the first
/// pass), the mode of its queue (`None`: the pair left the catalogue) and
/// whether that queue has entries.
fn automation_activity(
    record: Option<&AutomationRecord>,
    mode: Option<ObserverMode>,
    queue_has_entries: bool,
    now: DateTime<Utc>,
) -> Activity {
    let Some(record) = record else {
        // The next pass creates the record, due at once.
        return Activity::Due(mode.map(|_| now));
    };
    if record.runs_in_progress().next().is_some() {
        return Activity::Busy(BusyReason::ObserverRun(record.key.clone()));
    }
    if record.state.is_stopped() || record.state == AutomationState::Unrecognized {
        return Activity::Due(None);
    }
    if record.run_due_since.is_some() {
        return Activity::Due(Some(now));
    }
    match mode {
        Some(ObserverMode::Always) => Activity::Due(Some(record.next_run_at.unwrap_or(now))),
        Some(ObserverMode::OnEpisodes) if queue_has_entries => {
            Activity::Due(Some(record.next_run_at.unwrap_or(now)))
        }
        _ => Activity::Due(None),
    }
}

/// Any busy record wins; otherwise idle until the earliest timer.
fn verdict(activities: impl IntoIterator<Item = Activity>) -> SleepVerdict {
    let mut until: Option<DateTime<Utc>> = None;
    for activity in activities {
        match activity {
            Activity::Busy(reason) => return SleepVerdict::Busy(reason),
            Activity::Due(Some(at)) => until = Some(until.map_or(at, |until| until.min(at))),
            Activity::Due(None) => {}
        }
    }
    SleepVerdict::Idle { until }
}

impl ProtocolService {
    /// The sleep verdict over every task and, when the observer worker is
    /// enabled, every automation pair. Any read error keeps the instance
    /// awake.
    pub fn sleep_verdict(&self, observers_enabled: bool) -> SleepVerdict {
        let now = self.control.now();
        let tasks = match self.control.list_tasks() {
            Ok(tasks) => tasks,
            Err(error) => return SleepVerdict::Busy(BusyReason::Unreadable(error.to_string())),
        };
        // While scripts may not run, no timer of theirs is worth staying
        // awake for.
        // The scripts of a runtime wait while its worker cannot run them.
        let catalogue = self.catalogue();
        let holds = if observers_enabled {
            self.automation_holds(&catalogue)
        } else {
            BTreeMap::new()
        };
        let held = |automation: &str| {
            holds
                .get(&catalogue.automation_runtime_of(automation))
                .is_some_and(Option::is_some)
        };
        let any_runs = holds.values().any(Option::is_none);
        let mut activities: Vec<Activity> = tasks
            .iter()
            .map(|task| task_activity(task, now, observers_enabled && any_runs))
            .collect();
        if observers_enabled {
            match self.automation_activities(&catalogue, now) {
                Ok(automations) => activities.extend(
                    automations
                        .into_iter()
                        .filter(|(automation, activity)| {
                            !held(automation) || matches!(activity, Activity::Busy(_))
                        })
                        .map(|(_, activity)| activity),
                ),
                Err(error) => return SleepVerdict::Busy(BusyReason::Unreadable(error)),
            }
        }
        verdict(activities)
    }

    /// What every automation pair contributes, with its automation: those
    /// of the catalogue and the records of pairs that left it.
    fn automation_activities(
        &self,
        catalogue: &CatalogueSnapshot,
        now: DateTime<Utc>,
    ) -> Result<Vec<(String, Activity)>, String> {
        let catalog = self.automation_catalog(catalogue);
        let pairs = catalog_pairs(&catalog);
        let mut records: BTreeMap<AutomationKey, AutomationRecord> = self
            .observers
            .list_readable()
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|record| (record.key.clone(), record))
            .collect();
        let queues_with_entries: BTreeSet<String> = self
            .observers
            .list_queue_entries()
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|entry| entry.queue)
            .collect();
        let mut activities = Vec::new();
        for (key, queue) in &pairs {
            let record = records.remove(key);
            let activity = automation_activity(
                record.as_ref(),
                Some(queue.mode),
                queues_with_entries.contains(&key.queue),
                now,
            );
            activities.push((key.automation.clone(), activity));
        }
        for record in records.values() {
            let activity = automation_activity(Some(record), None, false, now);
            activities.push((record.key.automation.clone(), activity));
        }
        Ok(activities)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;
    use crate::automations::HookPhase;
    use crate::controller_protocol::service::observers::tests::Fixture;
    use crate::controller_protocol::service::tests::record_of;
    use crate::observers::ActiveRun;
    use crate::orchestration::{
        CapacityReservation, GateAutomation, GateScripts, QueuedInput, QueuedOperatorCommand,
        ReaderLease, TaskUsageWait, WatchedGate,
    };
    use narsor_protocol::controller::InputStatus;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap()
    }

    fn task(state: RunnerState, change: impl FnOnce(&mut TaskRecord)) -> TaskRecord {
        let mut record = record_of(None, state);
        change(&mut record);
        record
    }

    fn is_busy(activity: &Activity) -> bool {
        matches!(activity, Activity::Busy(_))
    }

    #[test]
    fn task_activity_follows_the_slot_and_timer_rules() {
        let now = now();
        let in_ = |minutes| now + Duration::minutes(minutes);
        let unsettled = QueuedInput {
            input_id: "i".into(),
            idempotency_key: "k".into(),
            pending_input_id: "p".into(),
            status: InputStatus::Queued,
            delivery: None,
            submitted_at: now,
            updated_at: now,
            detail: None,
            observer: None,
        };
        let gate: WatchedGate = serde_json::from_value(serde_json::json!({
            "episode": "input-1",
            "watch": { "step": "review", "queue": "mr-review" },
        }))
        .unwrap();
        let gate = WatchedGate {
            automation: Some(GateAutomation::entering(GateScripts {
                entry: vec!["label".into()],
                exit: Vec::new(),
            })),
            ..gate
        };
        let cases: Vec<(&str, TaskRecord, Option<Activity>)> = vec![
            ("running", task(RunnerState::Running, |_| {}), None),
            (
                "interrupted with a resume due",
                task(RunnerState::Interrupted, |t| {
                    t.resume.next_attempt_at = Some(in_(5))
                }),
                None,
            ),
            (
                "queued, waiting for a slot",
                task(RunnerState::Queued, |_| {}),
                Some(Activity::Due(Some(now))),
            ),
            (
                "queued with a reservation",
                task(RunnerState::Queued, |t| {
                    t.reservation = Some(CapacityReservation { granted_at: now })
                }),
                None,
            ),
            (
                "stopped holding its slot",
                task(RunnerState::Stopped, |t| t.slot_hold_until = Some(in_(30))),
                Some(Activity::Due(Some(in_(30)))),
            ),
            (
                "stopped on a usage wait",
                task(RunnerState::Stopped, |t| {
                    t.usage_wait = Some(TaskUsageWait {
                        harness: "claude-code".into(),
                        resets_at: None,
                        resume_at: in_(180),
                    })
                }),
                Some(Activity::Due(Some(in_(180)))),
            ),
            (
                "stopped with an unsettled answer",
                task(RunnerState::Stopped, |t| t.inputs.push(unsettled.clone())),
                None,
            ),
            (
                "stopped with a live reader",
                task(RunnerState::Stopped, |t| {
                    t.reader_lease = Some(ReaderLease {
                        since: now,
                        until: in_(4),
                    })
                }),
                None,
            ),
            (
                "stopped with a reader lease that ended",
                task(RunnerState::Stopped, |t| {
                    t.reader_lease = Some(ReaderLease {
                        since: in_(-10),
                        until: in_(-1),
                    })
                }),
                Some(Activity::Due(Some(in_(-1)))),
            ),
            (
                "paused at a gate with a script to run",
                task(RunnerState::Stopped, |t| {
                    t.watched_gate = Some(gate.clone())
                }),
                Some(Activity::Due(Some(now))),
            ),
            (
                "stopped by the owner at that gate",
                task(RunnerState::Stopped, |t| {
                    t.watched_gate = Some(gate.clone());
                    t.owner_stop = true;
                }),
                Some(Activity::Due(None)),
            ),
            (
                "stopped by the owner, a left gate still has a script to run",
                task(RunnerState::Stopped, |t| {
                    t.exiting_gates.push(gate.clone());
                    t.owner_stop = true;
                }),
                Some(Activity::Due(Some(now))),
            ),
            (
                "archived with every timer set",
                task(RunnerState::Archived, |t| {
                    t.slot_hold_until = Some(in_(30));
                    t.resume.next_attempt_at = Some(in_(5));
                    t.reader_lease = Some(ReaderLease {
                        since: now,
                        until: in_(4),
                    });
                    t.inputs.push(unsettled.clone());
                }),
                Some(Activity::Due(None)),
            ),
        ];
        for (case, record, expected) in cases {
            let activity = task_activity(&record, now, true);
            match expected {
                None => assert!(is_busy(&activity), "{case}: {activity:?}"),
                Some(expected) => assert_eq!(activity, expected, "{case}"),
            }
        }
    }

    /// #277: a pause keeps the exit ordered at the watched gate for the next
    /// start; it waits for a person, not for a runner.
    #[test]
    fn a_paused_task_with_a_kept_gate_exit_lets_the_instance_sleep() {
        use crate::orchestration::{OperatorCommand, OperatorCommandStatus, OwnerRef};
        let now = now();
        let command = |id: &str, command: OperatorCommand| QueuedOperatorCommand {
            command_id: id.into(),
            idempotency_key: id.into(),
            command,
            requested_by: OwnerRef::new("owner"),
            expected_generation: None,
            launch_generation: 1,
            status: OperatorCommandStatus::Queued,
            submitted_at: now,
            updated_at: now,
            detail: None,
        };
        let exit = command(
            "exit",
            OperatorCommand::Transition {
                target: "done".into(),
                forced: false,
                reason: None,
            },
        );
        let gate: WatchedGate = serde_json::from_value(serde_json::json!({
            "episode": "input-1",
            "watch": { "step": "review", "queue": "mr-review" },
        }))
        .unwrap();
        let paused = |state: RunnerState| {
            task(state, |t| {
                t.watched_gate = Some(gate.clone());
                t.operator_commands.push(exit.clone());
            })
        };
        let kept = paused(RunnerState::Stopped);
        assert!(kept.ordered_exit().is_some());
        assert_eq!(task_activity(&kept, now, true), Activity::Due(None));

        let mut other_command = paused(RunnerState::Stopped);
        other_command
            .operator_commands
            .push(command("chat", OperatorCommand::Interrupt));
        let mut other_answer = paused(RunnerState::Stopped);
        other_answer.inputs.push(QueuedInput {
            input_id: "i".into(),
            idempotency_key: "k".into(),
            pending_input_id: "another-step".into(),
            status: InputStatus::Queued,
            delivery: None,
            submitted_at: now,
            updated_at: now,
            detail: None,
            observer: None,
        });
        let busy = [
            ("a queued non-exit command", other_command),
            ("an unsettled answer for another input", other_answer),
            ("a running task", paused(RunnerState::Running)),
        ];
        for (case, record) in busy {
            let activity = task_activity(&record, now, true);
            assert!(is_busy(&activity), "{case}: {activity:?}");
        }
    }

    #[test]
    fn automation_activity_follows_the_schedule() {
        let now = now();
        let key = AutomationKey::new("review", "jira").unwrap();
        let record = |change: &dyn Fn(&mut AutomationRecord)| {
            let mut record = AutomationRecord::new(key.clone(), now - Duration::hours(1));
            change(&mut record);
            record
        };
        let claimed = record(&|r| {
            r.active_run = Some(ActiveRun {
                sequence: 1,
                phase: HookPhase::Check,
                script_digest: "sha256:0".into(),
                definition_digest: String::new(),
                claimed_at: now,
                deadline: now + Duration::minutes(5),
                token_digest: "sha256:1".into(),
                entry: None,
                exit_generation: None,
                runtime: None,
            })
        });
        let next = record(&|r| r.next_run_at = Some(now + Duration::minutes(20)));
        let errored = record(&|r| {
            r.state = AutomationState::Error;
            r.next_run_at = Some(now + Duration::minutes(20));
        });
        let always = Some(ObserverMode::Always);
        let episodes = Some(ObserverMode::OnEpisodes);
        let cases = [
            ("claimed run", Some(&claimed), always, false, None),
            (
                "always",
                Some(&next),
                always,
                false,
                Some(Activity::Due(Some(now + Duration::minutes(20)))),
            ),
            (
                "on episodes, no entries",
                Some(&next),
                episodes,
                false,
                Some(Activity::Due(None)),
            ),
            (
                "on episodes with entries",
                Some(&next),
                episodes,
                true,
                Some(Activity::Due(Some(now + Duration::minutes(20)))),
            ),
            (
                "error state",
                Some(&errored),
                always,
                true,
                Some(Activity::Due(None)),
            ),
            (
                "no record yet",
                None,
                always,
                false,
                Some(Activity::Due(Some(now))),
            ),
        ];
        for (case, record, mode, entries, expected) in cases {
            let activity = automation_activity(record, mode, entries, now);
            match expected {
                None => assert!(is_busy(&activity), "{case}: {activity:?}"),
                Some(expected) => assert_eq!(activity, expected, "{case}"),
            }
        }
    }

    #[test]
    fn verdict_takes_the_earliest_timer_and_any_busy() {
        let now = now();
        let later = now + Duration::hours(2);
        let sooner = now + Duration::hours(1);
        assert_eq!(
            verdict([
                Activity::Due(Some(later)),
                Activity::Due(None),
                Activity::Due(Some(sooner))
            ]),
            SleepVerdict::Idle {
                until: Some(sooner)
            }
        );
        assert_eq!(
            verdict([Activity::Due(None)]),
            SleepVerdict::Idle { until: None }
        );
        let busy = BusyReason::Unreadable("x".into());
        assert_eq!(
            verdict([Activity::Due(Some(sooner)), Activity::Busy(busy.clone())]),
            SleepVerdict::Busy(busy)
        );
    }

    #[test]
    fn a_disabled_observer_worker_does_not_keep_the_instance_awake() {
        let fixture = Fixture::new();
        fixture.queue("nightly", "jira", ObserverMode::Always);
        fixture.service.observer_pass();
        let now = fixture.now();
        assert_eq!(
            fixture.service.sleep_verdict(true),
            SleepVerdict::Idle { until: Some(now) }
        );
        assert_eq!(
            fixture.service.sleep_verdict(false),
            SleepVerdict::Idle { until: None }
        );
    }
}
