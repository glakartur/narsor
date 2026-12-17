//! The periodic pass over every instance, and the wake.
//!
//! Each pass reads the registry, then per instance its two Deployments and
//! its state ConfigMap, asks an awake server for its sleep status and acts
//! on [`decide`]: sleep (state first, then the controller to 0, then the
//! server), wake (server to 1, then the controller, then wait for
//! readiness), or repair a sleep or wake cut short between its two steps.
//! A Kubernetes or instance error is logged and the instance stays as it
//! is.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use narsor_protocol::internal::{OwnerIdentity, OwnerRuleIdentity};
use tokio::sync::watch;

use crate::decision::{decide, Action, Observation, Timing};
use crate::fleet::{Fleet, Phase, WakeResult};
use crate::instance_api::{InstanceApi, InstanceError};
use crate::kube::{
    KubeApi, KubeError, CONTROLLER_DEPLOYMENT, OWNER_CLAIM, OWNER_ISS, OWNER_SUB, OWNER_VALUE,
    SERVER_DEPLOYMENT, WAKE_AT,
};
use crate::wake_gate::Owner;

/// How often a waking server is asked whether it is ready.
const READY_POLL: Duration = Duration::from_secs(1);

/// How often a sleep looks whether the controller's Pod is gone.
const STOP_POLL: Duration = Duration::from_secs(1);

/// Longest a sleep waits for the controller's Pod before it stops the
/// server anyway.
const STOP_LIMIT: Duration = Duration::from_secs(30);

/// Longest a wake waits for readiness; after that the instance counts as
/// awake (its Deployments are at 1) and requests reach it — or fail with
/// `502` — as for any awake instance.
const READY_LIMIT: Duration = Duration::from_secs(300);

/// The supervisor: the fleet and the clients it acts through.
#[derive(Clone)]
pub struct Supervisor {
    fleet: Fleet,
    kube: Arc<dyn KubeApi>,
    api: Arc<dyn InstanceApi>,
    timing: Timing,
    sleep: bool,
    stop_poll: Duration,
}

impl Supervisor {
    /// A supervisor of `fleet`. With `sleep == false` it only follows the
    /// instances (the proxy needs their phase) and never scales one.
    pub fn new(
        fleet: Fleet,
        kube: Arc<dyn KubeApi>,
        api: Arc<dyn InstanceApi>,
        timing: Timing,
        sleep: bool,
    ) -> Self {
        Self {
            fleet,
            kube,
            api,
            timing,
            sleep,
            stop_poll: STOP_POLL,
        }
    }

    /// How often a sleep looks whether the controller's Pod is gone.
    pub fn with_stop_poll(mut self, poll: Duration) -> Self {
        self.stop_poll = poll;
        self
    }

    /// The fleet.
    pub fn fleet(&self) -> &Fleet {
        &self.fleet
    }

    /// The Kubernetes client.
    pub fn kube(&self) -> &Arc<dyn KubeApi> {
        &self.kube
    }

    /// Passes every `poll_interval`, forever.
    pub async fn run(self, poll_interval: Duration) {
        let mut interval = tokio::time::interval(poll_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            self.tick(Utc::now()).await;
        }
    }

    /// One pass at `now`.
    pub async fn tick(&self, now: DateTime<Utc>) {
        let registry = match self.kube.registry().await {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(%error, "gateway: cannot read the instance registry");
                return;
            }
        };
        self.fleet.retain(&registry);
        for (user, namespace) in &registry {
            if let Err(error) = self.check(user, namespace, now).await {
                tracing::warn!(user = ?user, %error, "gateway: instance check failed");
            }
        }
    }

    /// Waits until `user`'s instance is in no transition.
    pub async fn settled(&self, user: &str) {
        self.fleet.settled(user).await;
    }

    async fn check(
        &self,
        user: &str,
        namespace: &str,
        now: DateTime<Utc>,
    ) -> Result<(), KubeError> {
        if self.fleet.phase(user) == Some(Phase::Transition) {
            return Ok(());
        }
        let Some(server) = self.kube.deployment(namespace, SERVER_DEPLOYMENT).await? else {
            tracing::debug!(user = ?user, "gateway: the instance has no server Deployment yet");
            return Ok(());
        };
        let controller = self
            .kube
            .deployment(namespace, CONTROLLER_DEPLOYMENT)
            .await?;
        let state = self.kube.state(namespace).await?;
        let wake_at = state
            .get(WAKE_AT)
            .and_then(|text| DateTime::parse_from_rfc3339(text.trim()).ok())
            .map(|at| at.with_timezone(&Utc));
        let phase = if server.replicas > 0 {
            Phase::Awake
        } else {
            Phase::Asleep {
                owner: owner_of(&state),
                wake_at,
            }
        };
        self.fleet.observe(user, namespace, phase, now);
        if self.fleet.phase(user) == Some(Phase::Transition) {
            return Ok(());
        }
        let status = if server.replicas > 0 {
            self.sleep_status(user, namespace).await
        } else {
            None
        };
        let observation = Observation {
            server_replicas: server.replicas,
            controller_replicas: controller.map_or(0, |controller| controller.replicas),
            wake_at,
            status,
            open_connections: self.fleet.open_connections(user),
            last_request_at: self.fleet.last_request_at(user).unwrap_or(now),
        };
        if !self.sleep {
            return Ok(());
        }
        match decide(&observation, &self.timing, now) {
            Action::None => Ok(()),
            Action::Sleep { wake_at, owner } => {
                self.put_to_sleep(user, namespace, wake_at, owner, now)
                    .await
            }
            Action::Wake => {
                tracing::info!(user = ?user, "gateway: waking the instance for its next timer");
                drop(self.start_wake(user));
                Ok(())
            }
            Action::StartController if controller.is_some() => {
                tracing::info!(user = ?user, "gateway: starting the controller of an awake instance");
                self.kube.scale(namespace, CONTROLLER_DEPLOYMENT, 1).await
            }
            Action::StopController => {
                tracing::info!(user = ?user, "gateway: stopping the controller of a sleeping instance");
                self.kube.scale(namespace, CONTROLLER_DEPLOYMENT, 0).await
            }
            Action::StartController => Ok(()),
        }
    }

    /// The server's sleep status; `None` when it cannot be read. A secret
    /// the server refused is read again on the next pass.
    async fn sleep_status(
        &self,
        user: &str,
        namespace: &str,
    ) -> Option<narsor_protocol::internal::SleepStatus> {
        let secret = match self.fleet.secret(user) {
            Some(secret) => secret,
            None => match self.kube.gateway_secret(namespace).await {
                Ok(Some(secret)) => {
                    self.fleet.set_secret(user, Some(secret.clone()));
                    secret
                }
                Ok(None) => {
                    tracing::warn!(user = ?user, "gateway: the instance has no gateway secret");
                    return None;
                }
                Err(error) => {
                    tracing::warn!(user = ?user, %error, "gateway: cannot read the gateway secret");
                    return None;
                }
            },
        };
        match self.api.sleep_status(namespace, &secret).await {
            Ok(status) => {
                if let narsor_protocol::internal::SleepStatus::Idle {
                    owner, owner_rule, ..
                } = &status
                {
                    self.fleet.set_owner(
                        user,
                        Owner::from_status(owner.as_ref(), owner_rule.as_ref()),
                    );
                }
                Some(status)
            }
            Err(InstanceError::Unauthorized) => {
                tracing::warn!(user = ?user, "gateway: the instance refused the gateway secret; reading it again");
                self.fleet.set_secret(user, None);
                None
            }
            Err(error) => {
                tracing::debug!(user = ?user, %error, "gateway: no sleep status");
                None
            }
        }
    }

    /// Sleep: remember the owner and wake time, then the controller to 0,
    /// then the server. Starts only when no request opened since the
    /// decision.
    async fn put_to_sleep(
        &self,
        user: &str,
        namespace: &str,
        wake_at: Option<DateTime<Utc>>,
        owner: Option<Owner>,
        now: DateTime<Utc>,
    ) -> Result<(), KubeError> {
        if !self.fleet.begin_sleep(user, now, self.timing.idle_period) {
            return Ok(());
        }
        let mut entries = owner_entries(owner.as_ref());
        entries.insert(WAKE_AT.to_string(), wake_at.map(|at| at.to_rfc3339()));
        let steps = async {
            self.kube.write_state(namespace, &entries).await?;
            self.kube.scale(namespace, CONTROLLER_DEPLOYMENT, 0).await?;
            self.wait_controller_gone(user, namespace).await;
            self.kube.scale(namespace, SERVER_DEPLOYMENT, 0).await
        };
        match steps.await {
            Ok(()) => {
                tracing::info!(user = ?user, wake_at = ?wake_at, "gateway: the instance sleeps");
                self.fleet
                    .set_phase(user, Phase::Asleep { owner, wake_at }, now);
                Ok(())
            }
            Err(error) => {
                // The next pass reads where the Deployments stand.
                self.fleet.set_phase(user, Phase::Awake, now);
                Err(error)
            }
        }
    }

    /// Waits (bounded) until the controller's Pod is gone, so it can release
    /// its lease through the server before the server stops.
    async fn wait_controller_gone(&self, user: &str, namespace: &str) {
        let started = tokio::time::Instant::now();
        loop {
            match self.kube.deployment(namespace, CONTROLLER_DEPLOYMENT).await {
                Ok(Some(view)) if view.running > 0 => {}
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(user = ?user, %error, "gateway: cannot see the controller stop");
                    return;
                }
            }
            if started.elapsed() >= STOP_LIMIT {
                tracing::warn!(user = ?user, "gateway: the controller did not stop in time; stopping the server");
                return;
            }
            tokio::time::sleep(self.stop_poll).await;
        }
    }

    /// Wakes `user`'s instance and waits until it is ready or `wait` has
    /// passed. One wake per instance runs at a time; it goes on after the
    /// caller stops waiting.
    pub async fn wake(&self, user: &str, wait: Duration) -> WakeResult {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match self.fleet.phase(user) {
                None => return WakeResult::Failed("unknown instance".to_string()),
                Some(Phase::Awake) => return WakeResult::Ready,
                Some(Phase::Asleep { .. } | Phase::Transition) => {}
            }
            if let Some(mut outcome) = self.start_wake(user) {
                let finished = tokio::time::timeout_at(deadline, outcome.wait_for(Option::is_some));
                return match finished.await {
                    Ok(Ok(result)) => result.clone().unwrap_or(WakeResult::Waking),
                    Ok(Err(_)) => WakeResult::Failed("the wake was dropped".to_string()),
                    Err(_) => WakeResult::Waking,
                };
            }
            // A sleep in progress: wait for it, then wake.
            if tokio::time::timeout_at(deadline, self.fleet.settled(user))
                .await
                .is_err()
            {
                return WakeResult::Waking;
            }
        }
    }

    /// Joins or starts the wake of `user`'s instance; `None` when it is not
    /// asleep.
    fn start_wake(&self, user: &str) -> Option<watch::Receiver<Option<WakeResult>>> {
        self.fleet.join_wake(user, |sender, before| {
            let supervisor = self.clone();
            let user = user.to_string();
            tokio::spawn(async move {
                let result = supervisor.run_wake(&user, before).await;
                supervisor.fleet.end_wake(&user);
                sender.send_replace(Some(result));
            });
        })
    }

    async fn run_wake(&self, user: &str, before: Phase) -> WakeResult {
        let Some(namespace) = self.fleet.namespace_of(user) else {
            return WakeResult::Failed("unknown instance".to_string());
        };
        // The wake time is forgotten only once both Deployments are up: a
        // failed scale keeps it, so the next pass tries again.
        let steps = async {
            self.kube.scale(&namespace, SERVER_DEPLOYMENT, 1).await?;
            self.kube
                .scale(&namespace, CONTROLLER_DEPLOYMENT, 1)
                .await?;
            let forget = BTreeMap::from([(WAKE_AT.to_string(), None)]);
            self.kube.write_state(&namespace, &forget).await
        };
        if let Err(error) = steps.await {
            tracing::warn!(user = ?user, %error, "gateway: cannot wake the instance");
            // The next pass reads where the Deployments stand.
            self.fleet.set_phase(user, before, Utc::now());
            return WakeResult::Failed(error.to_string());
        }
        let started = tokio::time::Instant::now();
        while !self.api.ready(&namespace).await {
            if started.elapsed() >= READY_LIMIT {
                tracing::warn!(user = ?user, "gateway: the woken server did not become ready");
                break;
            }
            tokio::time::sleep(READY_POLL).await;
        }
        tracing::info!(user = ?user, "gateway: the instance is awake");
        self.fleet.set_phase(user, Phase::Awake, Utc::now());
        WakeResult::Ready
    }
}

/// The state keys of `owner`: the keys of the other kind (and all of them
/// without an owner) are removed.
fn owner_entries(owner: Option<&Owner>) -> BTreeMap<String, Option<String>> {
    let (iss, sub, claim, value) = match owner {
        None => (None, None, None, None),
        Some(Owner::Identity(owner)) => (Some(&owner.iss), Some(&owner.sub), None, None),
        Some(Owner::Rule(rule)) => (Some(&rule.iss), None, Some(&rule.claim), Some(&rule.value)),
    };
    [
        (OWNER_ISS, iss),
        (OWNER_SUB, sub),
        (OWNER_CLAIM, claim),
        (OWNER_VALUE, value),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.cloned()))
    .collect()
}

/// The owner written at sleep time, when all its parts are there: a rule
/// when a claim is written, otherwise the identity. A half-written owner
/// is none.
fn owner_of(state: &BTreeMap<String, String>) -> Option<Owner> {
    let part = |key: &str| {
        state
            .get(key)
            .map(|text| text.trim())
            .filter(|text| !text.is_empty())
    };
    let iss = part(OWNER_ISS)?.to_string();
    if state.contains_key(OWNER_CLAIM) || state.contains_key(OWNER_VALUE) {
        return Some(Owner::Rule(OwnerRuleIdentity {
            iss,
            claim: part(OWNER_CLAIM)?.to_string(),
            // The value is compared byte for byte: it is not trimmed.
            value: state.get(OWNER_VALUE).filter(|v| !v.is_empty())?.clone(),
        }));
    }
    Some(Owner::Identity(OwnerIdentity {
        iss,
        sub: part(OWNER_SUB)?.to_string(),
    }))
}
