//! The supervisor over an in-memory cluster and a fake instance API: when
//! an instance sleeps, what it remembers, and how it wakes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use narsor_gateway::decision::Timing;
use narsor_gateway::fleet::Fleet;
use narsor_gateway::instance_api::{InstanceApi, InstanceError, InstanceFuture};
use narsor_gateway::kube::{KubeApi, MemoryKube};
use narsor_gateway::supervisor::Supervisor;
use narsor_gateway::wake_gate::Owner;
use narsor_protocol::internal::{OwnerIdentity, OwnerRuleIdentity, SleepStatus};

const NS: &str = "narsor-u-alice";

/// Answers the sleep statuses queued with `push`, then the last one again;
/// ready when told so.
#[derive(Default)]
struct FakeInstance {
    statuses: Mutex<VecDeque<Result<SleepStatus, InstanceError>>>,
    ready: Mutex<bool>,
}

impl FakeInstance {
    fn answering(status: Result<SleepStatus, InstanceError>) -> Arc<Self> {
        let fake = Arc::new(Self::default());
        fake.push(status);
        fake
    }

    fn push(&self, status: Result<SleepStatus, InstanceError>) {
        self.statuses.lock().unwrap().push_back(status);
    }

    fn set_ready(&self, ready: bool) {
        *self.ready.lock().unwrap() = ready;
    }
}

impl InstanceApi for FakeInstance {
    fn sleep_status<'a>(
        &'a self,
        _namespace: &'a str,
        _secret: &'a str,
    ) -> InstanceFuture<'a, Result<SleepStatus, InstanceError>> {
        let mut statuses = self.statuses.lock().unwrap();
        let answer = if statuses.len() > 1 {
            statuses.pop_front().unwrap()
        } else {
            statuses
                .front()
                .cloned()
                .unwrap_or(Err(InstanceError::Unreachable("no answer".into())))
        };
        Box::pin(async move { answer })
    }

    fn ready<'a>(&'a self, _namespace: &'a str) -> InstanceFuture<'a, bool> {
        let ready = *self.ready.lock().unwrap();
        Box::pin(async move { ready })
    }
}

fn alice() -> OwnerIdentity {
    OwnerIdentity {
        iss: "https://issuer.example".into(),
        sub: "alice".into(),
    }
}

fn idle_until(until: Option<DateTime<Utc>>) -> SleepStatus {
    SleepStatus::Idle {
        until,
        owner: Some(alice()),
        claimed: true,
        owner_rule: None,
    }
}

/// A cluster with alice's instance, both Deployments at `replicas`.
fn cluster(replicas: u32) -> Arc<MemoryKube> {
    let kube = Arc::new(MemoryKube::default());
    kube.set_registry("alice", NS);
    kube.set_deployment(NS, "narsor-server", replicas);
    kube.set_deployment(NS, "narsor-controller", replicas);
    kube.set_secret(NS, "s3cret");
    kube
}

fn supervisor(kube: &Arc<MemoryKube>, api: &Arc<FakeInstance>) -> Supervisor {
    Supervisor::new(
        Fleet::default(),
        Arc::clone(kube) as Arc<dyn KubeApi>,
        Arc::clone(api) as Arc<dyn InstanceApi>,
        Timing::default(),
        true,
    )
}

#[tokio::test]
async fn an_idle_claimed_instance_sleeps_with_its_owner_and_wake_time() {
    let now = Utc::now();
    let kube = cluster(1);
    let api = FakeInstance::answering(Ok(idle_until(Some(now + Duration::hours(1)))));
    let supervisor = supervisor(&kube, &api);
    supervisor.tick(now - Duration::minutes(20)).await;
    kube.clear_calls();

    supervisor.tick(now).await;

    let state = kube.state_of(NS);
    assert_eq!(
        state.get("owner-iss").map(String::as_str),
        Some("https://issuer.example")
    );
    assert_eq!(state.get("owner-sub").map(String::as_str), Some("alice"));
    let wake_at = (now + Duration::minutes(58)).to_rfc3339();
    assert_eq!(state.get("wake-at"), Some(&wake_at));
    assert_eq!(
        kube.calls(),
        [
            format!("write_state {NS}"),
            format!("scale {NS} narsor-controller 0"),
            format!("scale {NS} narsor-server 0"),
        ]
    );
}

#[tokio::test]
async fn an_instance_owned_by_a_rule_sleeps_with_the_rule() {
    let now = Utc::now();
    let kube = cluster(1);
    // Left from an earlier sleep under a claimed owner.
    kube.set_state(NS, "owner-sub", "alice");
    let rule = OwnerRuleIdentity {
        iss: "https://issuer.example".into(),
        claim: "email".into(),
        value: "alice@x".into(),
    };
    let api = FakeInstance::answering(Ok(SleepStatus::Idle {
        until: None,
        owner: None,
        claimed: true,
        owner_rule: Some(rule.clone()),
    }));
    let supervisor = supervisor(&kube, &api);
    supervisor.tick(now - Duration::minutes(20)).await;

    supervisor.tick(now).await;

    let state = kube.state_of(NS);
    let owner_keys: Vec<_> = ["owner-iss", "owner-sub", "owner-claim", "owner-value"]
        .into_iter()
        .map(|key| state.get(key).map(String::as_str))
        .collect();
    assert_eq!(
        owner_keys,
        [
            Some("https://issuer.example"),
            None,
            Some("email"),
            Some("alice@x")
        ]
    );
    assert_eq!(kube.replicas(NS, "narsor-server"), Some(0));
    assert_eq!(supervisor.fleet().owner("alice"), Some(Owner::Rule(rule)));
}

#[tokio::test]
async fn a_half_written_owner_is_no_owner() {
    let cases = [
        (
            "identity",
            &[
                ("owner-iss", "https://issuer.example"),
                ("owner-sub", "alice"),
            ][..],
            Some(Owner::Identity(alice())),
        ),
        (
            "a claim without its value",
            &[
                ("owner-iss", "https://issuer.example"),
                ("owner-sub", "alice"),
                ("owner-claim", "email"),
            ],
            None,
        ),
        (
            "a value without its issuer",
            &[("owner-claim", "email"), ("owner-value", "alice@x")],
            None,
        ),
    ];
    for (case, state, expected) in cases {
        let kube = cluster(0);
        for (key, value) in state {
            kube.set_state(NS, key, value);
        }
        let supervisor = supervisor(&kube, &Arc::new(FakeInstance::default()));

        supervisor.tick(Utc::now()).await;

        assert_eq!(supervisor.fleet().owner("alice"), expected, "{case}");
    }
}

#[tokio::test]
async fn a_sleeping_instance_wakes_at_its_wake_time() {
    let now = Utc::now();
    let kube = cluster(0);
    kube.set_state(NS, "wake-at", &(now - Duration::minutes(1)).to_rfc3339());
    let api = FakeInstance::answering(Ok(idle_until(None)));
    api.set_ready(true);
    let supervisor = supervisor(&kube, &api);

    supervisor.tick(now).await;
    supervisor.settled("alice").await;

    let scales: Vec<String> = kube
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("scale"))
        .collect();
    assert_eq!(
        scales,
        [
            format!("scale {NS} narsor-server 1"),
            format!("scale {NS} narsor-controller 1"),
        ]
    );
    assert_eq!(kube.state_of(NS).get("wake-at"), None);
}

#[tokio::test]
async fn a_restarted_gateway_keeps_awake_instances_awake_for_an_idle_period() {
    let kube = cluster(1);
    let api = FakeInstance::answering(Ok(idle_until(None)));
    let supervisor = supervisor(&kube, &api);

    supervisor.tick(Utc::now()).await;

    assert_eq!(kube.calls(), Vec::<String>::new());
    assert_eq!(kube.replicas(NS, "narsor-server"), Some(1));
}

#[tokio::test]
async fn an_instance_whose_status_cannot_be_read_stays_awake() {
    let now = Utc::now();
    let kube = cluster(1);
    let api = FakeInstance::answering(Err(InstanceError::Unreachable("refused".into())));
    let supervisor = supervisor(&kube, &api);
    supervisor.tick(now - Duration::hours(1)).await;

    supervisor.tick(now).await;

    assert_eq!(kube.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_rejected_secret_is_read_again() {
    let now = Utc::now();
    let kube = cluster(1);
    let api = FakeInstance::answering(Err(InstanceError::Unauthorized));
    api.push(Ok(SleepStatus::Busy));
    let supervisor = supervisor(&kube, &api);

    supervisor.tick(now).await;
    supervisor.tick(now).await;

    assert_eq!(kube.secret_reads(NS), 2);
}

#[tokio::test]
async fn a_failed_wake_keeps_the_wake_time() {
    let now = Utc::now();
    let kube = cluster(0);
    let wake_at = (now - Duration::minutes(1)).to_rfc3339();
    kube.set_state(NS, "wake-at", &wake_at);
    kube.fail_scale(true);
    let api = FakeInstance::answering(Ok(idle_until(None)));
    let supervisor = supervisor(&kube, &api);

    supervisor.tick(now).await;
    supervisor.settled("alice").await;

    assert_eq!(kube.state_of(NS).get("wake-at"), Some(&wake_at));
    assert_eq!(kube.replicas(NS, "narsor-server"), Some(0));
}

#[tokio::test]
async fn the_server_stops_only_after_the_controller_is_gone() {
    let now = Utc::now();
    let kube = cluster(1);
    // The controller's Pod needs two more looks to go away.
    kube.set_stop_lag(NS, "narsor-controller", 2);
    let api = FakeInstance::answering(Ok(idle_until(None)));
    let supervisor = supervisor(&kube, &api).with_stop_poll(std::time::Duration::from_millis(10));
    supervisor.tick(now - Duration::minutes(20)).await;
    kube.clear_calls();

    supervisor.tick(now).await;

    assert_eq!(
        kube.calls(),
        [
            format!("write_state {NS}"),
            format!("scale {NS} narsor-controller 0"),
            format!("gone {NS} narsor-controller"),
            format!("scale {NS} narsor-server 0"),
        ]
    );
}
