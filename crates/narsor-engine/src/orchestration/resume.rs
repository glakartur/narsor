//! Counting workload losses for the automatic resume (R5, R6).
//!
//! The control plane counts a loss when the task enters `Interrupted`, from
//! where and when the workload was actually lost (remembered already when
//! the task went to `Unknown` first):
//!
//! | loss                                              | count     | next attempt          |
//! |---------------------------------------------------|-----------|-----------------------|
//! | from `PauseRequested`                             | unchanged | none (owner decides)  |
//! | with a permanent provisioning cause (quota, image, refused) | unchanged | none (exhausted at once) |
//! | reported under a newer lease epoch than the launch | unchanged | now (at most `limit` in a row, then counted) |
//! | from `Provisioning`, or ready shorter than the window | +1     | delay of that attempt, or exhausted past the limit |
//! | ready at least the stability window               | 1         | now                   |
//!
//! A loss after a run of at least the stability window starts both counts
//! anew first, so a restart loss after it is free again and the next
//! counted loss is attempt 1.
//!
//! The resume policy then only reads the outcome: an attempt that is due
//! and not exhausted ([`TaskRecord::auto_resume_due`]), resumed through
//! `ControlPlane::auto_resume`.

use super::model::{
    Observation, ResumeExhaustion, RunnerState, TaskEvent, TaskEventKind, TaskRecord, WorkloadLoss,
};
use chrono::{DateTime, Duration, Utc};
use narsor_protocol::controller::{RunnerProblem, RUNNER_PROBLEM_SECRET_UNAVAILABLE};

/// The prefix of the idempotency keys of the resume policy's commands
/// (`auto-resume:<generation>`), reserved: an owner's key may not use it.
pub const AUTO_RESUME_KEY_PREFIX: &str = "auto-resume:";

/// The idempotency key of the policy's resume of a task interrupted at
/// `generation`: one per interruption, however often the pass sees it.
pub fn auto_resume_key(generation: u64) -> String {
    format!("{AUTO_RESUME_KEY_PREFIX}{generation}")
}

/// The prefix of the idempotency keys of the resume that ends a task's wait
/// for its harness's usage limit (`usage-resume:<generation>`), reserved
/// like [`AUTO_RESUME_KEY_PREFIX`].
pub const USAGE_RESUME_KEY_PREFIX: &str = "usage-resume:";

/// The idempotency key of the resume of a task that waits for its usage
/// limit at `generation`: one per wait, however often the pass sees it due.
pub fn usage_resume_key(generation: u64) -> String {
    format!("{USAGE_RESUME_KEY_PREFIX}{generation}")
}

/// The prefix of the idempotency keys of the slot-release policy's commands
/// (`slot-release:<generation>`), reserved like [`AUTO_RESUME_KEY_PREFIX`].
pub const SLOT_RELEASE_KEY_PREFIX: &str = "slot-release:";

/// The idempotency key of the policy's pause of the task running at
/// `generation`: one per run, however often a trigger sees it due.
pub fn slot_release_key(generation: u64) -> String {
    format!("{SLOT_RELEASE_KEY_PREFIX}{generation}")
}

/// The idempotency key of the owner's early release of the slot of the task
/// running at `generation`. Not reserved: the owner's keys are free, and
/// this one only serves [`ControlPlane::release_slot_now`].
pub fn owner_slot_release_key(generation: u64) -> String {
    format!("owner-release-slot:{generation}")
}

/// The prefix of the idempotency keys of the commands a lowered limit of
/// concurrent tasks causes (`limit-stop:<generation>`), reserved like
/// [`AUTO_RESUME_KEY_PREFIX`].
pub const LIMIT_STOP_KEY_PREFIX: &str = "limit-stop:";

/// The idempotency key of the policy's pause of the task running at
/// `generation`: one per run, however often a pass finds the overshoot.
pub fn limit_stop_key(generation: u64) -> String {
    format!("{LIMIT_STOP_KEY_PREFIX}{generation}")
}

/// The key of the receipt that returns a stopped task to the queue, as the
/// resume that starts it again later (see [`limit_stop_key`]).
pub fn limit_requeue_key(generation: u64) -> String {
    format!("{LIMIT_STOP_KEY_PREFIX}requeue:{generation}")
}

/// The prefix of the idempotency keys of the pause the owner's *Stop*
/// begins with (`stop-pause:<key of the stop>`), reserved like
/// [`AUTO_RESUME_KEY_PREFIX`]: it tells a stop from a pause
/// ([`TaskRecord::owner_stop`]).
pub const STOP_PAUSE_KEY_PREFIX: &str = "stop-pause:";

/// The idempotency key of the pause of the stop with `stop_key`.
pub fn stop_pause_key(stop_key: &str) -> String {
    format!("{STOP_PAUSE_KEY_PREFIX}{stop_key}")
}

/// The prefix of the idempotency keys of the pause that stops a task whose
/// step failed before a change of its step or its environment
/// (`implicit-stop:<key of the work>`), reserved like
/// [`AUTO_RESUME_KEY_PREFIX`]: it tells that pause from the owner's own
/// ([`TaskRecord::implicit_stop_pending`]).
pub const IMPLICIT_STOP_KEY_PREFIX: &str = "implicit-stop:";

/// The idempotency key of the pause that stops a task before the work with
/// `work_key` applies.
pub fn implicit_stop_key(work_key: &str) -> String {
    format!("{IMPLICIT_STOP_KEY_PREFIX}{work_key}")
}

/// The prefix of the work key of an environment refresh that stops a task
/// whose step failed (`refresh-environment:<generation>`): only the stop
/// under this key lets the refresh through while the task pauses
/// ([`TaskRecord::environment_refresh_refusal`]).
pub const REFRESH_ENVIRONMENT_WORK_PREFIX: &str = "refresh-environment:";

/// The prefix of the idempotency keys of the resume that work sent to a
/// paused task causes (`work-resume:<key of the work>`), reserved like
/// [`AUTO_RESUME_KEY_PREFIX`]: a retry of the work resumes the task once.
pub const WORK_RESUME_KEY_PREFIX: &str = "work-resume:";

/// The prefix of the idempotency keys of what observers send to a task
/// (`observer:<run id>:<random>`), reserved like [`AUTO_RESUME_KEY_PREFIX`]:
/// an owner's key never collides with an observer's, nor the resume either
/// causes.
pub const OBSERVER_KEY_PREFIX: &str = "observer:";

/// The idempotency key of the answer the observer run `run_id` gives to the
/// gate episode `episode` (`task decide`): one per run and episode, so a
/// retry of the same answer by the same run returns the input it queued,
/// and another answer of that run for the episode is refused.
pub fn observer_decide_key(run_id: &str, episode: &str) -> String {
    format!("{OBSERVER_KEY_PREFIX}{run_id}:decide:{episode}")
}

/// The idempotency key prefixes only a policy may use, each with what it is
/// reserved for: an owner's command, answer or operator command may not
/// carry one.
pub const RESERVED_KEY_PREFIXES: [(&str, &str); 8] = [
    (AUTO_RESUME_KEY_PREFIX, "the resume policy"),
    (
        USAGE_RESUME_KEY_PREFIX,
        "the resume after a usage-limit wait",
    ),
    (SLOT_RELEASE_KEY_PREFIX, "the slot-release policy"),
    (LIMIT_STOP_KEY_PREFIX, "the limit of concurrent tasks"),
    (
        WORK_RESUME_KEY_PREFIX,
        "the resume that work sent to a paused task causes",
    ),
    (STOP_PAUSE_KEY_PREFIX, "the pause of a stop"),
    (
        IMPLICIT_STOP_KEY_PREFIX,
        "the stop before a change of a failed step",
    ),
    (OBSERVER_KEY_PREFIX, "observers"),
];

/// The idempotency key of the resume caused by the work with `work_key`.
pub fn work_resume_key(work_key: &str) -> String {
    format!("{WORK_RESUME_KEY_PREFIX}{work_key}")
}

/// How the control plane resumes a task after its workload was lost.
///
/// Fixed for every backend (no per-task or per-workflow setting); only
/// tests shorten it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumePolicy {
    /// The delay before each consecutive attempt, first attempt first. Its
    /// length is the limit: one more consecutive loss exhausts it.
    pub attempt_delays: Vec<Duration>,
    /// How long a runner must have been ready for its loss to count as
    /// following a successful start, which starts the count anew.
    pub stability_window: Duration,
}

impl Default for ResumePolicy {
    fn default() -> Self {
        Self {
            attempt_delays: vec![
                Duration::zero(),
                Duration::seconds(30),
                Duration::minutes(2),
                Duration::minutes(10),
                Duration::minutes(30),
            ],
            stability_window: Duration::minutes(10),
        }
    }
}

impl ResumePolicy {
    /// How many consecutive attempts are made at most.
    pub fn limit(&self) -> u32 {
        u32::try_from(self.attempt_delays.len()).unwrap_or(u32::MAX)
    }

    /// The delay before attempt `attempt` (1-based); `None` past the limit.
    fn delay(&self, attempt: u32) -> Option<Duration> {
        let index = usize::try_from(attempt.checked_sub(1)?).ok()?;
        self.attempt_delays.get(index).copied()
    }
}

/// Counts the task's remembered loss as it enters `Interrupted`: plans the
/// next attempt, or gives up with a reason naming the loss.
pub(crate) fn count_loss(record: &mut TaskRecord, policy: &ResumePolicy, now: DateTime<Utc>) {
    let Some(loss) = record.resume.last_loss.clone() else {
        return;
    };
    let started_successfully = loss.from != RunnerState::Provisioning
        && record
            .running_since
            .is_some_and(|since| loss.at - since >= policy.stability_window);
    let restarted = record
        .workload_epoch
        .is_some_and(|epoch| loss.lease_epoch > epoch);
    let resume = &mut record.resume;
    resume.next_attempt_at = None;
    resume.last_loss_uncounted = false;
    // Lost before a safe point: what the owner wanted was a pause.
    if loss.from == RunnerState::PauseRequested {
        return;
    }
    // A launch spec this build does not run fails every attempt the same
    // way: give up at once, with why, so the task waits for its owner.
    if let Some(problem) = narsor_protocol::launch::unrunnable_launch_spec_version(u64::from(
        record.launch_spec.version,
    )) {
        resume.exhausted = Some(ResumeExhaustion {
            reason: exhaustion_reason(Some(&problem)),
            at: now,
            announced: false,
        });
        return;
    }
    // The backend refused the workload for a cause another attempt does not
    // change (a quota, an image, a refused spec): give up at once, so the
    // owner sees why and decides (#308).
    if loss
        .cause
        .is_some_and(narsor_protocol::controller::ProvisioningFailureCause::is_permanent)
    {
        resume.exhausted = Some(ResumeExhaustion {
            reason: exhaustion_reason(loss.reason.as_deref()),
            at: now,
            announced: false,
        });
        return;
    }
    // The runner said why it stopped, and another attempt meets the same
    // problem until the owner repairs it (a missing secret): give up at
    // once with what to repair (#325).
    let permanent = loss.runner_problem.as_ref().and_then(|problem| {
        permanent_runner_problem(problem, &record.launch_spec).map(|reason| (problem, reason))
    });
    if let Some((problem, reason)) = permanent {
        tracing::info!(
            task = %record.task_id,
            code = %problem.code,
            "resume: the runner's problem is permanent; no automatic resume"
        );
        resume.exhausted = Some(ResumeExhaustion {
            reason: exhaustion_reason(Some(&reason)),
            at: now,
            announced: false,
        });
        return;
    }
    // A runner that stayed up starts the count anew, whatever lost it.
    if started_successfully {
        resume.consecutive_losses = 0;
        resume.uncounted_losses = 0;
    }
    // Found by a controller that took over since the launch (a restart):
    // the loss says nothing about whether the task can run. Only so many in
    // a row, though: past the limit a controller that keeps restarting
    // counts like any other loss, so a crash loop ends in an exhaustion.
    if restarted && resume.uncounted_losses < policy.limit() {
        resume.uncounted_losses += 1;
        resume.last_loss_uncounted = true;
        resume.next_attempt_at = Some(now);
        return;
    }
    resume.consecutive_losses = resume.consecutive_losses.saturating_add(1);
    match policy.delay(resume.consecutive_losses) {
        Some(delay) => resume.next_attempt_at = Some(now + delay),
        None => {
            resume.exhausted = Some(ResumeExhaustion {
                reason: exhaustion_reason(loss.reason.as_deref()),
                at: now,
                announced: false,
            })
        }
    }
}

/// Pure display helpers over the public task protocol. Re-export these from
/// orchestration for internal callers while clients depend only on protocol.
pub use narsor_protocol::display::{
    exhaustion_loss, loss_state, LossState, EXHAUSTION_REASON_PREFIX, RESUME_ATTEMPT_LIMIT,
    UNSPECIFIED_LOSS,
};

/// What the owner must repair for a runner problem that another attempt
/// meets again, or `None` when another attempt may pass.
fn permanent_runner_problem(
    problem: &RunnerProblem,
    launch_spec: &narsor_model::domain::TaskLaunchSpec,
) -> Option<String> {
    if problem.code != RUNNER_PROBLEM_SECRET_UNAVAILABLE {
        return None;
    }
    let name = secret_name(&problem.message);
    let locator = name.and_then(|name| {
        launch_spec
            .pinned_environment()?
            .secrets
            .iter()
            .find(|secret| secret.name == name)
            .map(|secret| secret.key.as_str())
    });
    let what = match name {
        Some(name) => format!("the runner cannot get the secret '{name}'"),
        None => "the runner cannot get a declared secret".to_string(),
    };
    let key = name.unwrap_or("<secret name>");
    let place = match locator.and_then(|locator| locator.split_once('/')) {
        Some((secret, key)) => format!("key '{key}' in the Secret '{secret}'"),
        None => match locator {
            Some(locator) => format!("'{locator}'"),
            None => format!(
                "key '{key}' in the Secret '{DEFAULT_TASK_SECRETS}' on Kubernetes, unless the \
                 backend configuration names another Secret"
            ),
        },
    };
    Some(format!(
        "{what} ({}). Set its value at {place}, then resume the task",
        problem.message
    ))
}

/// The name a runner's secret problem is about: its message starts with
/// `secret '<name>'` (the runner's own wording).
fn secret_name(message: &str) -> Option<&str> {
    let rest = &message[message.find("secret '")? + "secret '".len()..];
    let name = &rest[..rest.find('\'')?];
    (!name.is_empty()).then_some(name)
}

/// The Secret a Kubernetes backend reads task secrets from by default.
const DEFAULT_TASK_SECRETS: &str = "narsor-task-secrets";

/// Why the policy gave up, for people.
fn exhaustion_reason(loss_reason: Option<&str>) -> String {
    format!(
        "{EXHAUSTION_REASON_PREFIX}{}",
        loss_reason.unwrap_or(UNSPECIFIED_LOSS)
    )
}

/// The loss of a task that went `Interrupted` or `Unknown` before losses
/// were remembered, read from its event log: the runner state before the last
/// move into either. A log that does not show it reads as a loss while
/// running, which the policy resumes.
pub(crate) fn loss_from_history(record: &TaskRecord, events: &[TaskEvent]) -> WorkloadLoss {
    let lost = |runner_state: RunnerState| {
        matches!(
            runner_state,
            RunnerState::Interrupted | RunnerState::Unknown
        )
    };
    let entered = events
        .windows(2)
        .rev()
        .find(|pair| lost(pair[1].runner_state) && !lost(pair[0].runner_state));
    let lost_report = record
        .observed
        .as_ref()
        .filter(|observed| matches!(observed.observation, Observation::WorkloadLost { .. }));
    let reason = lost_report.and_then(|observed| observed.summary.detail.clone());
    let cause = lost_report.and_then(|observed| observed.summary.cause);
    let termination = lost_report.and_then(|observed| observed.summary.termination.clone());
    let runner_problem = super::control_plane::current_runner_problem(record);
    match entered {
        Some(pair) => WorkloadLoss {
            from: pair[0].runner_state,
            at: pair[1].at,
            lease_epoch: match pair[1].kind {
                TaskEventKind::ControllerReported { lease_epoch, .. } => lease_epoch,
                _ => record.last_report_epoch.unwrap_or(0),
            },
            reason,
            cause,
            termination,
            runner_problem,
        },
        None => WorkloadLoss {
            from: RunnerState::Running,
            at: record.last_event.at,
            lease_epoch: record.last_report_epoch.unwrap_or(0),
            reason,
            cause,
            termination,
            runner_problem,
        },
    }
}
