//! Admission of runner requests, and the timed run of their store work.
//!
//! Store work holds a task's lock and cannot be cancelled once it runs on
//! the blocking pool. A time limit alone would therefore let each retry
//! against a stuck task hold one more blocking thread until the lock frees.
//! Admission bounds that:
//!
//! ```text
//! request ─► global permit free? ─ no ─► 503 overloaded, at once
//!               │ yes
//!               ▼
//!   credential gate runs under the global permit only
//!               │ identity verified
//!               ▼
//!   permit of the verified task free? ─ no ─► 503 overloaded, at once
//!               │ yes
//!               ▼
//!   store work on the blocking pool, permits moved into it
//!               │
//!     ends in time ─► its answer
//!     over the limit ─► warning, 503 slow_store; the work goes on and
//!                       keeps its permits until it ends
//! ```
//!
//! A request with a large body (the snapshot) reads it between the permits
//! and the store work ([`ProtocolService::run_runner_step_with_input`]), so
//! the bodies a task holds in memory are bounded by its permits.
//!
//! Getting a permit never waits. The per-task permit is keyed by the task of
//! the *authenticated* identity, never by a task a token names before it is
//! verified: a caller with forged tokens cannot use up the permits of the
//! real runner of a task.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::TaskId;

/// What is in flight: runner requests in the process and per task.
#[derive(Debug, Default)]
struct InFlight {
    global: usize,
    tasks: HashMap<TaskId, usize>,
}

/// The limits of runner requests in flight, and the count of what is.
#[derive(Debug)]
pub(in crate::controller_protocol::service) struct RunnerAdmission {
    max_global: usize,
    max_per_task: usize,
    in_flight: Arc<Mutex<InFlight>>,
}

impl RunnerAdmission {
    pub(in crate::controller_protocol::service) fn new(
        max_global: usize,
        max_per_task: usize,
    ) -> Self {
        Self {
            max_global,
            max_per_task,
            in_flight: Arc::default(),
        }
    }

    /// A permit of the process, or `None` when the limit is reached.
    /// Never waits.
    fn admit(&self) -> Option<RunnerPermit> {
        let mut in_flight = lock(&self.in_flight);
        if in_flight.global >= self.max_global {
            return None;
        }
        in_flight.global += 1;
        Some(RunnerPermit {
            in_flight: Arc::clone(&self.in_flight),
            max_per_task: self.max_per_task,
            task: None,
        })
    }
}

/// One runner request in flight. It frees what it holds when it drops, so
/// moving it into the blocking work keeps it held until the work ends.
struct RunnerPermit {
    in_flight: Arc<Mutex<InFlight>>,
    max_per_task: usize,
    task: Option<TaskId>,
}

impl RunnerPermit {
    /// Adds the permit of `task_id`, the task of a verified identity.
    /// Returns `false` when the task has its limit in flight. Never waits.
    fn bind_task(&mut self, task_id: &TaskId) -> bool {
        let mut in_flight = lock(&self.in_flight);
        let held = in_flight.tasks.entry(task_id.clone()).or_default();
        if *held >= self.max_per_task {
            // The entry is empty only when the limit is zero.
            if *held == 0 {
                in_flight.tasks.remove(task_id);
            }
            return false;
        }
        *held += 1;
        self.task = Some(task_id.clone());
        true
    }
}

impl Drop for RunnerPermit {
    fn drop(&mut self) {
        let mut in_flight = lock(&self.in_flight);
        in_flight.global = in_flight.global.saturating_sub(1);
        if let Some(task_id) = self.task.take() {
            if let Some(held) = in_flight.tasks.get_mut(&task_id) {
                *held = held.saturating_sub(1);
                if *held == 0 {
                    in_flight.tasks.remove(&task_id);
                }
            }
        }
    }
}

/// The counts stay consistent whatever a panicking holder did.
fn lock(in_flight: &Mutex<InFlight>) -> MutexGuard<'_, InFlight> {
    in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ProtocolService {
    /// Runs one store step of a runner request on the blocking pool, under
    /// admission and the time limit of [`ProtocolConfig::runner_request_limit`].
    ///
    /// `task` is the task of the verified identity; `None` for the
    /// credential gate, which has no verified identity yet and takes the
    /// permit of the process only. `kind` names the request in the warning.
    ///
    /// Over a limit in flight the answer is `overloaded` at once. When the
    /// step does not end in time, the answer is `slow_store`; the step is
    /// not cancelled, and keeps its permits until it ends.
    ///
    /// [`ProtocolConfig::runner_request_limit`]: crate::controller_protocol::service::ProtocolConfig::runner_request_limit
    pub async fn run_runner_step<T>(
        service: &Arc<Self>,
        task: Option<&TaskId>,
        kind: &'static str,
        work: impl FnOnce(&ProtocolService) -> ProtocolResult<T> + Send + 'static,
    ) -> ProtocolResult<T>
    where
        T: Send + 'static,
    {
        let permit = Self::admit_runner_step(service, task)?;
        Self::run_admitted(service, permit, task, kind, work).await
    }

    /// [`Self::run_runner_step`] for a request whose body is read after the
    /// permits are taken. `read` is the read; it runs under the permits and
    /// is not under the time limit (a body takes as long as its sender's
    /// link). The work gets what `read` returned and runs on the blocking
    /// pool, so a decode of a large body there never holds an async worker.
    /// A task therefore has at most its own limit of such bodies in memory.
    ///
    /// The answer is `Err` with what `read` refused with, `Ok` with the
    /// answer of [`Self::run_runner_step`] otherwise. Admission comes first:
    /// over a limit in flight, `read` does not run.
    pub async fn run_runner_step_with_input<I, T, E>(
        service: &Arc<Self>,
        task: &TaskId,
        kind: &'static str,
        read: impl std::future::Future<Output = Result<I, E>>,
        work: impl FnOnce(&ProtocolService, I) -> ProtocolResult<T> + Send + 'static,
    ) -> Result<ProtocolResult<T>, E>
    where
        I: Send + 'static,
        T: Send + 'static,
    {
        let permit = match Self::admit_runner_step(service, Some(task)) {
            Ok(permit) => permit,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let input = read.await?;
        Ok(
            Self::run_admitted(service, permit, Some(task), kind, move |service| {
                work(service, input)
            })
            .await,
        )
    }

    /// The permits of one runner request: the process's, and the task's when
    /// `task` is the task of a verified identity. Never waits.
    fn admit_runner_step(
        service: &Arc<Self>,
        task: Option<&TaskId>,
    ) -> ProtocolResult<RunnerPermit> {
        let retry_after = service.config.store_retry_after;
        let mut permit = service
            .runner_admission
            .admit()
            .ok_or_else(|| ProtocolError::overloaded(retry_after))?;
        if let Some(task_id) = task {
            if !permit.bind_task(task_id) {
                return Err(ProtocolError::overloaded(retry_after));
            }
        }
        Ok(permit)
    }

    /// Runs `work` on the blocking pool with `permit` moved into it, and
    /// waits for it up to the time limit.
    async fn run_admitted<T>(
        service: &Arc<Self>,
        permit: RunnerPermit,
        task: Option<&TaskId>,
        kind: &'static str,
        work: impl FnOnce(&ProtocolService) -> ProtocolResult<T> + Send + 'static,
    ) -> ProtocolResult<T>
    where
        T: Send + 'static,
    {
        let retry_after = service.config.store_retry_after;
        let started = Instant::now();
        let worker = Arc::clone(service);
        let step = tokio::task::spawn_blocking(move || {
            // Held until the work ends, also when the request gave up.
            let _permit = permit;
            work(&worker)
        });
        match tokio::time::timeout(service.config.runner_request_limit, step).await {
            Ok(joined) => joined.map_err(|error| ProtocolError::Internal(error.to_string()))?,
            Err(_elapsed) => {
                tracing::warn!(
                    task = %task.map_or("unknown", TaskId::as_str),
                    kind,
                    elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "runner protocol: request over its time limit"
                );
                Err(ProtocolError::slow_store(retry_after))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str) -> TaskId {
        TaskId::parse(name).unwrap()
    }

    #[test]
    fn permits_never_wait_and_come_back_when_dropped() {
        let admission = RunnerAdmission::new(3, 2);
        let (a, b) = (task("task-a"), task("task-b"));

        let mut first = admission.admit().unwrap();
        let mut second = admission.admit().unwrap();
        assert!(first.bind_task(&a));
        assert!(second.bind_task(&a));
        // The task is at its limit; another task is not.
        let mut third = admission.admit().unwrap();
        assert!(!third.bind_task(&a));
        assert!(third.bind_task(&b));
        // The process is at its limit.
        assert!(admission.admit().is_none());

        drop(first);
        let mut fourth = admission.admit().unwrap();
        assert!(fourth.bind_task(&a));
        drop((second, third, fourth));
        assert!(lock(&admission.in_flight).tasks.is_empty());
        assert_eq!(lock(&admission.in_flight).global, 0);
    }
}
