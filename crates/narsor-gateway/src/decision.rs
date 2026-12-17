//! What the supervisor does with one instance, from what it observed.

use chrono::{DateTime, Utc};
use narsor_protocol::internal::SleepStatus;

use crate::wake_gate::Owner;

/// The timing of sleep and wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// No client request for this long before an instance may sleep.
    pub idle_period: chrono::Duration,
    /// An instance sleeps only when its next timer is further away.
    pub min_sleep_window: chrono::Duration,
    /// It wakes this long before its next timer.
    pub start_margin: chrono::Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            idle_period: chrono::Duration::minutes(15),
            min_sleep_window: chrono::Duration::minutes(10),
            start_margin: chrono::Duration::minutes(2),
        }
    }
}

/// What the supervisor knows of one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// `spec.replicas` of `narsor-server`.
    pub server_replicas: u32,
    /// `spec.replicas` of `narsor-controller`.
    pub controller_replicas: u32,
    /// `wake-at` of the instance's `narsor-gateway-state`.
    pub wake_at: Option<DateTime<Utc>>,
    /// The server's sleep status; `None`: asleep or unreachable.
    pub status: Option<SleepStatus>,
    /// Client connections open through the gateway.
    pub open_connections: usize,
    /// The last client request, or when the gateway first saw it awake.
    pub last_request_at: DateTime<Utc>,
}

/// What to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing.
    None,
    /// Put it to sleep: controller to 0, then server; remember the owner
    /// and when to wake.
    Sleep {
        wake_at: Option<DateTime<Utc>>,
        owner: Option<Owner>,
    },
    /// Wake it: server to 1, then controller.
    Wake,
    /// An awake server without its controller: start the controller.
    StartController,
    /// A sleeping server with its controller: stop the controller.
    StopController,
}

/// What to do with the instance observed as `observation` at `now`.
///
/// Asleep (server at 0): wake when `wake_at` came; a controller still
/// running is stopped. Awake: sleep when the server is idle and claimed, no
/// connection is open, the last request is older than the idle period and
/// the next timer is further away than the minimum window — also when the
/// controller is already at 0 (a sleep cut short between its two steps);
/// otherwise a stopped controller is started again.
pub fn decide(observation: &Observation, timing: &Timing, now: DateTime<Utc>) -> Action {
    if observation.server_replicas == 0 {
        if observation.wake_at.is_some_and(|wake_at| wake_at <= now) {
            return Action::Wake;
        }
        if observation.controller_replicas > 0 {
            return Action::StopController;
        }
        return Action::None;
    }
    if let Some(SleepStatus::Idle {
        until,
        owner,
        claimed: true,
        owner_rule,
    }) = &observation.status
    {
        let quiet = observation.open_connections == 0
            && now - observation.last_request_at >= timing.idle_period;
        let window = until.is_none_or(|until| until - now > timing.min_sleep_window);
        if quiet && window {
            return Action::Sleep {
                wake_at: until.map(|until| until - timing.start_margin),
                owner: Owner::from_status(owner.as_ref(), owner_rule.as_ref()),
            };
        }
    }
    if observation.controller_replicas == 0 {
        return Action::StartController;
    }
    Action::None
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use narsor_protocol::internal::OwnerIdentity;

    use super::*;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, hour, minute, 0).unwrap()
    }

    fn alice() -> OwnerIdentity {
        OwnerIdentity {
            iss: "https://issuer".into(),
            sub: "alice".into(),
        }
    }

    fn idle(until: Option<DateTime<Utc>>, claimed: bool) -> Option<SleepStatus> {
        Some(SleepStatus::Idle {
            until,
            owner: claimed.then(alice),
            claimed,
            owner_rule: None,
        })
    }

    #[test]
    fn decide_follows_the_sleep_rules() {
        let awake = Observation {
            server_replicas: 1,
            controller_replicas: 1,
            wake_at: None,
            status: idle(None, true),
            open_connections: 0,
            last_request_at: at(11, 44),
        };
        let with = |change: &dyn Fn(&mut Observation)| {
            let mut observation = awake.clone();
            change(&mut observation);
            observation
        };
        let asleep = |wake_at: Option<DateTime<Utc>>, controller: u32| Observation {
            server_replicas: 0,
            controller_replicas: controller,
            wake_at,
            status: None,
            ..awake.clone()
        };
        let sleep = |wake_at| Action::Sleep {
            wake_at,
            owner: Some(Owner::Identity(alice())),
        };
        let cases = [
            ("idle, nothing due", awake.clone(), sleep(None)),
            (
                "idle until 13:00",
                with(&|o| o.status = idle(Some(at(13, 0)), true)),
                sleep(Some(at(12, 58))),
            ),
            (
                "the window is too short",
                with(&|o| o.status = idle(Some(at(12, 9)), true)),
                Action::None,
            ),
            (
                "a timer is overdue",
                with(&|o| o.status = idle(Some(at(11, 59)), true)),
                Action::None,
            ),
            (
                "an open connection",
                with(&|o| o.open_connections = 1),
                Action::None,
            ),
            (
                "a recent request",
                with(&|o| o.last_request_at = at(11, 46)),
                Action::None,
            ),
            (
                "unclaimed",
                with(&|o| o.status = idle(None, false)),
                Action::None,
            ),
            (
                "busy",
                with(&|o| o.status = Some(SleepStatus::Busy)),
                Action::None,
            ),
            (
                "status unknown while awake",
                with(&|o| o.status = None),
                Action::None,
            ),
            (
                "the controller already stopped, idle: finish the sleep",
                with(&|o| o.controller_replicas = 0),
                sleep(None),
            ),
            (
                "asleep until 12:30",
                asleep(Some(at(12, 30)), 0),
                Action::None,
            ),
            (
                "asleep, wake time came",
                asleep(Some(at(11, 59)), 0),
                Action::Wake,
            ),
            ("asleep, no wake time", asleep(None, 0), Action::None),
            (
                "awake server, stopped controller, busy",
                with(&|o| {
                    o.controller_replicas = 0;
                    o.status = Some(SleepStatus::Busy);
                }),
                Action::StartController,
            ),
            (
                "sleeping server, running controller",
                asleep(None, 1),
                Action::StopController,
            ),
        ];
        for (case, observation, expected) in cases {
            assert_eq!(
                decide(&observation, &Timing::default(), at(12, 0)),
                expected,
                "{case}"
            );
        }
    }
}
