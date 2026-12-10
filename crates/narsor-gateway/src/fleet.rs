//! What the gateway remembers per instance: the open client connections,
//! the last client request, the phase it last saw, and a wake in flight.
//! Nothing else: the Deployments and the state ConfigMap are the truth, and
//! a restarted gateway starts from them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use narsor_protocol::internal::OwnerIdentity;
use tokio::sync::watch;

/// Where an instance stands, as the gateway saw it last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The server runs: requests are forwarded.
    Awake,
    /// The server is scaled to 0; the owner and next wake time are those
    /// written at sleep time.
    Asleep {
        owner: Option<OwnerIdentity>,
        wake_at: Option<DateTime<Utc>>,
    },
    /// The gateway is putting it to sleep or waking it: requests wait.
    Transition,
}

/// How a wake ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeResult {
    /// The server answers.
    Ready,
    /// Not ready by the caller's deadline; the wake goes on.
    Waking,
    /// The cluster refused a step; the message is for the log.
    Failed(String),
}

#[derive(Debug)]
struct EntryState {
    phase: Phase,
    open: usize,
    last_request_at: DateTime<Utc>,
    secret: Option<String>,
    /// The owner the server last named, kept while it says busy.
    owner: Option<OwnerIdentity>,
    wake: Option<watch::Receiver<Option<WakeResult>>>,
}

/// One instance.
#[derive(Debug)]
pub(crate) struct Entry {
    namespace: String,
    state: Mutex<EntryState>,
    changed: watch::Sender<u64>,
}

impl Entry {
    fn state(&self) -> MutexGuard<'_, EntryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_phase(&self, phase: Phase) {
        self.state().phase = phase;
        self.changed.send_modify(|generation| *generation += 1);
    }
}

/// The instances the gateway knows, by user.
#[derive(Debug, Clone, Default)]
pub struct Fleet {
    entries: Arc<Mutex<BTreeMap<String, Arc<Entry>>>>,
}

/// Counts one open request (or event stream) while it lives.
#[derive(Debug)]
pub struct RequestGuard {
    entry: Arc<Entry>,
    status: Option<StatusCode>,
    activity: bool,
}

impl RequestGuard {
    /// The instance's phase now.
    pub fn phase(&self) -> Phase {
        self.entry.state().phase.clone()
    }

    /// Whether the request is the owner's (a verified token): only then
    /// does its answer count as activity.
    pub fn count_as_activity(&mut self, activity: bool) {
        self.activity = activity;
    }

    /// The instance answered `status`: an owner's request the instance did
    /// not refuse counts as activity now and again when the answer ends.
    pub fn answered(&mut self, status: StatusCode, at: DateTime<Utc>) {
        if self.activity {
            self.status = Some(status);
            note(&self.entry, status, at);
        }
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        let mut state = self.entry.state();
        state.open = state.open.saturating_sub(1);
        drop(state);
        if let Some(status) = self.status {
            note(&self.entry, status, Utc::now());
        }
    }
}

/// A `401`/`403` is a refused caller: a scanner or a stranger must not
/// keep an instance awake.
fn note(entry: &Entry, status: StatusCode, at: DateTime<Utc>) {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return;
    }
    let mut state = entry.state();
    if at > state.last_request_at {
        state.last_request_at = at;
    }
}

impl Fleet {
    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Entry>>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn entry(&self, user: &str) -> Option<Arc<Entry>> {
        self.entries().get(user).cloned()
    }

    /// The users the gateway knows.
    pub fn users(&self) -> Vec<String> {
        self.entries().keys().cloned().collect()
    }

    /// The namespace of `user`'s instance.
    pub fn namespace_of(&self, user: &str) -> Option<String> {
        self.entry(user).map(|entry| entry.namespace.clone())
    }

    /// The phase of `user`'s instance.
    pub fn phase(&self, user: &str) -> Option<Phase> {
        self.entry(user).map(|entry| entry.state().phase.clone())
    }

    /// Opens a request to `user`'s instance: counted until the guard drops.
    /// Read the phase through the guard, after it counts, so a sleep that
    /// starts at the same time either sees the request or is seen by it.
    pub fn open_request(&self, user: &str) -> Option<RequestGuard> {
        let entry = self.entry(user)?;
        entry.state().open += 1;
        Some(RequestGuard {
            entry,
            status: None,
            activity: false,
        })
    }

    /// Requests and event streams open to `user`'s instance.
    pub fn open_connections(&self, user: &str) -> usize {
        self.entry(user).map_or(0, |entry| entry.state().open)
    }

    /// The last client request to `user`'s instance (or when the gateway
    /// first saw it awake).
    pub fn last_request_at(&self, user: &str) -> Option<DateTime<Utc>> {
        self.entry(user).map(|entry| entry.state().last_request_at)
    }

    /// Waits until `user`'s instance is in no transition.
    pub async fn settled(&self, user: &str) {
        let Some(entry) = self.entry(user) else {
            return;
        };
        let mut changed = entry.changed.subscribe();
        while entry.state().phase == Phase::Transition {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    /// Keeps only the users of the registry (a removed instance is
    /// forgotten).
    pub(crate) fn retain(&self, users: &BTreeMap<String, String>) {
        self.entries().retain(|user, entry| {
            users
                .get(user)
                .is_some_and(|namespace| *namespace == entry.namespace)
        });
    }

    /// Records what the supervisor read of `user`'s instance. A user first
    /// seen awake, or seen awake again, counts as active at `now`: a
    /// restarted gateway never puts an instance to sleep at once. A
    /// transition in progress is left alone.
    pub(crate) fn observe(&self, user: &str, namespace: &str, phase: Phase, now: DateTime<Utc>) {
        let mut entries = self.entries();
        let entry = entries.entry(user.to_string()).or_insert_with(|| {
            Arc::new(Entry {
                namespace: namespace.to_string(),
                state: Mutex::new(EntryState {
                    phase: phase.clone(),
                    open: 0,
                    last_request_at: now,
                    secret: None,
                    owner: None,
                    wake: None,
                }),
                changed: watch::channel(0).0,
            })
        });
        let entry = Arc::clone(entry);
        drop(entries);
        let mut state = entry.state();
        if state.phase == Phase::Transition {
            return;
        }
        if phase == Phase::Awake && state.phase != Phase::Awake && now > state.last_request_at {
            state.last_request_at = now;
        }
        if state.phase != phase {
            state.phase = phase;
            drop(state);
            entry.changed.send_modify(|generation| *generation += 1);
        }
    }

    /// Starts a sleep of `user`'s instance when it is still awake, has no
    /// open request and was idle for `idle_period` at `now`: then the phase
    /// is [`Phase::Transition`] and `true` is returned.
    pub(crate) fn begin_sleep(
        &self,
        user: &str,
        now: DateTime<Utc>,
        idle_period: chrono::Duration,
    ) -> bool {
        let Some(entry) = self.entry(user) else {
            return false;
        };
        let mut state = entry.state();
        let quiet = state.phase == Phase::Awake
            && state.open == 0
            && now - state.last_request_at >= idle_period;
        if quiet {
            state.phase = Phase::Transition;
            drop(state);
            entry.changed.send_modify(|generation| *generation += 1);
        }
        quiet
    }

    /// Ends a transition of `user`'s instance in `phase`.
    pub(crate) fn set_phase(&self, user: &str, phase: Phase, now: DateTime<Utc>) {
        if let Some(entry) = self.entry(user) {
            if phase == Phase::Awake {
                let mut state = entry.state();
                if now > state.last_request_at {
                    state.last_request_at = now;
                }
            }
            entry.set_phase(phase);
        }
    }

    /// The owner of `user`'s instance as last known: from the server's
    /// sleep status, or the state written at sleep time.
    pub fn owner(&self, user: &str) -> Option<OwnerIdentity> {
        let entry = self.entry(user)?;
        let state = entry.state();
        match &state.phase {
            Phase::Asleep { owner, .. } => owner.clone(),
            _ => state.owner.clone(),
        }
    }

    /// Records the owner the server named.
    pub(crate) fn set_owner(&self, user: &str, owner: Option<OwnerIdentity>) {
        if let Some(entry) = self.entry(user) {
            entry.state().owner = owner;
        }
    }

    /// The cached gateway secret of `user`'s instance.
    pub(crate) fn secret(&self, user: &str) -> Option<String> {
        self.entry(user)
            .and_then(|entry| entry.state().secret.clone())
    }

    /// Caches (or, with `None`, forgets) the gateway secret.
    pub(crate) fn set_secret(&self, user: &str, secret: Option<String>) {
        if let Some(entry) = self.entry(user) {
            entry.state().secret = secret;
        }
    }

    /// Joins the wake in flight of `user`'s instance, or — when it is
    /// asleep and none is — starts one: the phase becomes
    /// [`Phase::Transition`] and `start` gets the sender of its outcome.
    /// `None` when the instance is unknown or not asleep.
    pub(crate) fn join_wake(
        &self,
        user: &str,
        start: impl FnOnce(watch::Sender<Option<WakeResult>>, Phase),
    ) -> Option<watch::Receiver<Option<WakeResult>>> {
        let entry = self.entry(user)?;
        let mut state = entry.state();
        if let Some(wake) = &state.wake {
            return Some(wake.clone());
        }
        if !matches!(state.phase, Phase::Asleep { .. }) {
            return None;
        }
        let before = std::mem::replace(&mut state.phase, Phase::Transition);
        let (sender, receiver) = watch::channel(None);
        state.wake = Some(receiver.clone());
        drop(state);
        entry.changed.send_modify(|generation| *generation += 1);
        start(sender, before);
        Some(receiver)
    }

    /// The wake of `user`'s instance ended.
    pub(crate) fn end_wake(&self, user: &str) {
        if let Some(entry) = self.entry(user) {
            entry.state().wake = None;
        }
    }
}
