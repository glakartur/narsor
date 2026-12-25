//! The observer worker's long-poll claim (U6): an entry, exit or `check`
//! script starts as soon as it is due, not at the worker's next poll.
//!
//! ```text
//! claim     a run is due                    → that run, at once (hook runs
//!                                             before `check` runs)
//!           none is due                     → wait for a wake or the limit
//!                                             (ProtocolConfig::observer_claim_wait),
//!                                             then look again
//!           the limit passed, none due      → nothing
//!           waiting claims released         → nothing, at once (shutdown)
//! wake      a task's gate was entered or    → its entry or exit scripts
//!           left, an exit was held (an        may be due
//!           answer, an operator command),
//!           or it was archived
//!           an entry or exit script attempt → the task's next one may be due
//!           ended
//!           a run's result was recorded     → its pair is free again
//!           the owner stopped a task        → the runs of its gate ended
//!           a stopped task was continued    → its gate's scripts may be due
//!           the periodic pass ended         → ticks it flagged, runs it lost,
//!                                             retry times and deadlines
//!                                             that came meanwhile
//! ```
//!
//! A worker with a run in progress waits on the same wake for the run's end
//! ([`ProtocolService::observer_run_ended_waiting`]): it then kills the
//! script instead of letting it run to its time limit.
//!
//! The wake is a `watch` channel, not a `Notify`: a claim subscribes before
//! its first look, so a wake that lands while it looks is never lost, and
//! the channel's value says whether claims were released for good. Wakes
//! coalesce: many changes during one look cost one more look.
//!
//! Time-based due points (the next tick, a hook's retry time, a run's
//! deadline) wake no claim by themselves: the periodic pass wakes it within
//! its interval (5 s). A tick becomes claimable only through the pass
//! anyway, and finding the earliest retry time would cost as much as a
//! claim.

use std::sync::Arc;

use narsor_protocol::controller::ObserverClaimRequest;

use super::schedule::ClaimedObserverRun;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::automation_worker::WorkerScope;
use crate::controller_protocol::service::ProtocolService;
use crate::observers::RunId;

impl ProtocolService {
    /// Claims the next due run like [`ProtocolService::claim_observer_run`],
    /// waiting for one up to [`ProtocolConfig::observer_claim_wait`]; `None`
    /// when none became due by then, or when waiting claims were released.
    ///
    /// `bearer` is the worker's credential, checked again at every look: one
    /// that ended while the claim waited gets no run. `body` is what the
    /// worker says of its secrets and `start` scripts, `None` from an older one;
    /// while it lacks something the claim waits its time and gets nothing,
    /// and the next claim says anew.
    ///
    /// [`ProtocolConfig::observer_claim_wait`]: crate::controller_protocol::service::ProtocolConfig::observer_claim_wait
    pub async fn claim_observer_run_waiting(
        self: Arc<Self>,
        bearer: String,
        body: Option<ObserverClaimRequest>,
    ) -> ProtocolResult<Option<ClaimedObserverRun>> {
        self.wait_on_claims(move |service| service.claim_observer_run_as(&bearer, body.as_ref()))
            .await
    }

    /// Whether the run `run_id` ended without its worker's result (the
    /// owner stopped its task, it was lost), waiting for that up to
    /// [`ProtocolConfig::observer_claim_wait`]; at once for a run not in
    /// progress. `false` when it goes on, or when the server stops: a worker
    /// never ends a script for that. A run that is not the worker of
    /// `scope`'s to run is not found.
    ///
    /// [`ProtocolConfig::observer_claim_wait`]: crate::controller_protocol::service::ProtocolConfig::observer_claim_wait
    pub async fn observer_run_ended_waiting(
        self: Arc<Self>,
        scope: WorkerScope,
        run_id: RunId,
    ) -> ProtocolResult<bool> {
        self.refuse_other_runtime(&scope, &run_id)?;
        let ended = self
            .wait_on_claims(move |service| {
                let record = service.observers.load(&run_id.key)?;
                let running =
                    record.is_some_and(|record| record.run_in_progress(run_id.sequence).is_some());
                Ok((!running).then_some(()))
            })
            .await?;
        Ok(ended.is_some())
    }

    /// Repeats `look` at every wake of the claims until it finds something;
    /// `None` at [`ProtocolConfig::observer_claim_wait`], and as soon as the
    /// waiting claims are released. Each look runs off the async workers: it
    /// reads files under locks.
    ///
    /// [`ProtocolConfig::observer_claim_wait`]: crate::controller_protocol::service::ProtocolConfig::observer_claim_wait
    async fn wait_on_claims<T: Send + 'static>(
        self: Arc<Self>,
        look: impl Fn(&Self) -> ProtocolResult<Option<T>> + Send + Sync + 'static,
    ) -> ProtocolResult<Option<T>> {
        // Before the first look: a wake during a look is seen after it.
        let mut wakes = self.observer_claims.subscribe();
        let deadline = tokio::time::Instant::now() + self.config.observer_claim_wait;
        let look = Arc::new(look);
        loop {
            if *wakes.borrow_and_update() {
                return Ok(None);
            }
            let (service, look) = (Arc::clone(&self), Arc::clone(&look));
            let found = tokio::task::spawn_blocking(move || look(&service))
                .await
                .map_err(|error| ProtocolError::Internal(error.to_string()))??;
            if found.is_some() || tokio::time::Instant::now() >= deadline {
                return Ok(found);
            }
            tokio::select! {
                changed = wakes.changed() => {
                    if changed.is_err() {
                        return Ok(None);
                    }
                }
                () = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    /// Wakes waiting claims: a run may have become due.
    pub fn wake_observer_claims(&self) {
        self.observer_claims.send_modify(|_| {});
    }

    /// Releases waiting claims at once, and every later claim answers at
    /// once: the server stops.
    pub fn release_observer_claims(&self) {
        self.observer_claims.send_replace(true);
    }
}
