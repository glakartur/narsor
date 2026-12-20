//! Whether the Docker daemon of the Docker work mode answers, checked
//! again and again (R1–R5).
//!
//! The shared [`DockerState`] holds two values: whether the daemon answered
//! the last check (`None` until the first one) and the last daemon id read.
//! A failed check sets "does not answer" and keeps the id, so a heartbeat
//! still names the daemon the published local image is in.
//!
//! Three things write the state:
//!
//! - the `docker-check` thread ([`DockerCheck::start`]), which reads the
//!   daemon id every [`DockerCheckIntervals::down`] while the daemon does not
//!   answer and every [`DockerCheckIntervals::up`] while it does;
//! - environment assembly, which reads the id while none is known;
//! - the start of a container ([`DockerCheck::answered`] and
//!   [`DockerCheck::failed`] from the availability check the start already
//!   makes). A failure there wakes the thread to the frequent interval.
//!
//! A change of either value wakes the backend ([`WakeSignal`]), so an idle
//! controller loop sends a heartbeat with the new state at once. The thread
//! holds only the state, the transport and the wake signal; it stops when
//! the last backend that can nudge it is dropped.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use narsor_controller_runtime::backend::WakeSignal;

use super::container::docker::DockerTransport;

/// How often the daemon is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DockerCheckIntervals {
    /// While the daemon does not answer.
    pub down: Duration,
    /// While the daemon answers.
    pub up: Duration,
}

impl Default for DockerCheckIntervals {
    /// 15 seconds while the daemon does not answer, 5 minutes while it does.
    fn default() -> Self {
        Self {
            down: Duration::from_secs(15),
            up: Duration::from_secs(5 * 60),
        }
    }
}

/// What is known of the daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockerReading {
    /// Whether the daemon answered the last check; `None` before the first.
    pub answers: Option<bool>,
    /// The last daemon id read, kept while the daemon does not answer.
    pub daemon_id: Option<String>,
}

/// The shared [`DockerReading`], and the signal a change of it wakes.
#[derive(Debug, Clone)]
pub struct DockerState(Arc<StateInner>);

#[derive(Debug)]
struct StateInner {
    reading: Mutex<DockerReading>,
    wake: WakeSignal,
}

impl DockerState {
    /// Nothing known yet; a change wakes `wake`.
    pub fn new(wake: WakeSignal) -> Self {
        Self(Arc::new(StateInner {
            reading: Mutex::new(DockerReading::default()),
            wake,
        }))
    }

    /// What is known now.
    pub fn reading(&self) -> DockerReading {
        self.0
            .reading
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records that the daemon answered, with its id when it was read
    /// (`None` keeps the last one). Returns whether anything changed.
    pub fn record_answer(&self, daemon_id: Option<String>) -> bool {
        self.update(|reading| {
            reading.answers = Some(true);
            if daemon_id.is_some() {
                reading.daemon_id = daemon_id;
            }
        })
    }

    /// Records that the daemon does not answer; the last id is kept.
    /// Returns whether anything changed.
    pub fn record_failure(&self) -> bool {
        self.update(|reading| reading.answers = Some(false))
    }

    fn update(&self, change: impl FnOnce(&mut DockerReading)) -> bool {
        let changed = {
            let mut reading = self
                .0
                .reading
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let before = reading.clone();
            change(&mut reading);
            *reading != before
        };
        if changed {
            self.0.wake.wake();
        }
        changed
    }
}

/// Reads the daemon id once and records the result in `state`. Returns
/// how long to wait before the next check.
pub fn check_once(
    docker: &dyn DockerTransport,
    state: &DockerState,
    intervals: &DockerCheckIntervals,
) -> Duration {
    match docker.daemon_id() {
        Ok(id) => {
            if state.record_answer(Some(id)) {
                tracing::info!(reading = ?state.reading(), "local backend: the Docker daemon answers");
            }
            intervals.up
        }
        Err(error) => {
            if state.record_failure() {
                tracing::warn!(%error, "local backend: the Docker daemon does not answer; checking again every {:?}", intervals.down);
            }
            intervals.down
        }
    }
}

/// The backend's handle of the check: the shared state, and the nudge
/// that wakes the `docker-check` thread once it runs. Cloning shares both.
#[derive(Debug, Clone)]
pub struct DockerCheck {
    state: DockerState,
    intervals: DockerCheckIntervals,
    /// Set when the thread starts. The thread stops when the last clone of
    /// this `Arc` is dropped.
    nudge: Arc<OnceLock<Mutex<Sender<()>>>>,
}

impl DockerCheck {
    /// A check that has not run yet; a change of its state wakes `wake`.
    pub fn new(wake: WakeSignal, intervals: DockerCheckIntervals) -> Self {
        Self {
            state: DockerState::new(wake),
            intervals,
            nudge: Arc::new(OnceLock::new()),
        }
    }

    /// The shared state.
    pub fn state(&self) -> &DockerState {
        &self.state
    }

    /// Records that the daemon answered (see [`DockerState::record_answer`]).
    pub fn answered(&self, daemon_id: Option<String>) {
        self.state.record_answer(daemon_id);
    }

    /// Records that the daemon does not answer, and wakes the thread to
    /// check again after the frequent interval (R3).
    pub fn failed(&self) {
        self.state.record_failure();
        if let Some(nudge) = self.nudge.get() {
            let _ = nudge
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(());
        }
    }

    /// Checks the daemon now, on the calling thread (a blocking call), then
    /// keeps checking it on the `docker-check` thread. Once only: a second
    /// call does nothing.
    pub fn start(&self, docker: Arc<dyn DockerTransport>) {
        if self.nudge.get().is_some() {
            return;
        }
        let first = check_once(docker.as_ref(), &self.state, &self.intervals);
        let (sender, nudges) = mpsc::channel();
        if self.nudge.set(Mutex::new(sender)).is_err() {
            return;
        }
        let state = self.state.clone();
        let intervals = self.intervals;
        let spawned = std::thread::Builder::new()
            .name("docker-check".into())
            .spawn(move || keep_checking(docker.as_ref(), &state, &intervals, &nudges, first));
        if let Err(error) = spawned {
            tracing::warn!(%error, "local backend: cannot check Docker in the background; only task starts check it");
        }
    }
}

/// Checks `docker` when `first` has passed and then at the interval each
/// check returns. A nudge brings the next check forward to the frequent
/// interval. Returns when every sender of `nudges` is gone.
fn keep_checking(
    docker: &dyn DockerTransport,
    state: &DockerState,
    intervals: &DockerCheckIntervals,
    nudges: &Receiver<()>,
    first: Duration,
) {
    let mut due = Instant::now() + first;
    loop {
        match nudges.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(()) => due = due.min(Instant::now() + intervals.down),
            Err(RecvTimeoutError::Timeout) => {
                due = Instant::now() + check_once(docker, state, intervals);
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::container::docker_fake::FakeDocker;

    const INTERVALS: DockerCheckIntervals = DockerCheckIntervals {
        down: Duration::from_millis(20),
        up: Duration::from_secs(3600),
    };

    fn reading(answers: bool, daemon_id: Option<&str>) -> DockerReading {
        DockerReading {
            answers: Some(answers),
            daemon_id: daemon_id.map(str::to_string),
        }
    }

    /// Waits, in real time, up to ten seconds for `check`.
    fn eventually(check: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// AE1, AE3, R5: a check records what the daemon says and picks the
    /// next interval from it; a failure keeps the last id and a success
    /// reads the id again.
    #[test]
    fn each_check_records_the_daemon_and_keeps_the_last_id_while_it_is_down() {
        let docker = FakeDocker::new();
        let state = DockerState::new(WakeSignal::new());
        // Each step: whether the daemon is down, its id, then what the
        // check records and how long until the next one.
        let steps = [
            (
                "down at start",
                true,
                "A",
                reading(false, None),
                INTERVALS.down,
            ),
            ("up", false, "A", reading(true, Some("A")), INTERVALS.up),
            (
                "down again",
                true,
                "A",
                reading(false, Some("A")),
                INTERVALS.down,
            ),
            (
                "up on another daemon",
                false,
                "B",
                reading(true, Some("B")),
                INTERVALS.up,
            ),
        ];
        for (step, down, id, expected, next) in steps {
            docker.set_unreachable(down);
            docker.set_daemon_id(id);
            assert_eq!(check_once(&docker, &state, &INTERVALS), next, "{step}");
            assert_eq!(state.reading(), expected, "{step}");
        }
    }

    /// F1: the thread keeps checking a daemon that is down at start and
    /// sees it answer within a few frequent intervals; a change wakes the
    /// backend's signal.
    #[test]
    fn the_thread_sees_a_daemon_that_starts_late() {
        let docker = Arc::new(FakeDocker::new());
        docker.set_unreachable(true);
        let wake = WakeSignal::new();
        let woken = wake.listen();
        let check = DockerCheck::new(wake, INTERVALS);

        check.start(docker.clone());
        assert_eq!(check.state().reading(), reading(false, None));
        docker.set_unreachable(false);

        assert!(eventually(|| check.state().reading().answers == Some(true)));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::ZERO, woken.woken())
                .await
                .expect("a change wakes the backend");
        });
    }
}
