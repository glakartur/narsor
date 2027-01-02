//! The owner's secret requests reach the store of the backend: through the
//! controller that holds the lease, or the server's own automations
//! directory on a local backend.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::Duration;
use narsor_protocol::controller::{
    CommandsQuery, HeartbeatRequest, ImageCapability, ImageUser, SecretListing, SecretOp,
    SecretOutcome, SecretRuntime, SecretValue, CONTROLLER_UNAVAILABLE,
};
use narsor_shared::automation_secrets::AutomationSecretsDir;

use super::SecretRequestError;
use crate::controller_protocol::credentials::ControllerIdentity;
use crate::controller_protocol::error::ProtocolError;
use crate::controller_protocol::service::test_launches::NoLaunches;
use crate::controller_protocol::service::{ProtocolConfig, ProtocolService};
use crate::orchestration::ControlPlane;
use crate::persistence::ServerStatePaths;

const USER: ImageUser = ImageUser {
    uid: 1000,
    gid: 1000,
};

fn kubernetes() -> Option<ImageCapability> {
    Some(ImageCapability::Registry { user: USER })
}

fn docker() -> Option<ImageCapability> {
    Some(ImageCapability::Docker {
        daemon_id: "daemon".into(),
        user: USER,
    })
}

struct Fx {
    root: PathBuf,
    service: Arc<ProtocolService>,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fx {
    fn new() -> Self {
        Self::with_timeout(StdDuration::from_secs(10))
    }

    fn with_timeout(timeout: StdDuration) -> Self {
        let root = std::env::temp_dir().join(format!("narsor-secrets-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let control = ControlPlane::new(ServerStatePaths::new(root.join("state")));
        let config = ProtocolConfig {
            secret_request_timeout: timeout,
            ..ProtocolConfig::default()
        };
        let service = ProtocolService::with_config(control, Arc::new(NoLaunches::empty()), config)
            .with_automation_secrets(AutomationSecretsDir::new(
                root.join("state"),
                Some(root.join("automation-secrets")),
            ));
        Self {
            root,
            service: Arc::new(service),
        }
    }

    /// An enrolled controller that reported `capability`.
    fn controller(&self, capability: Option<ImageCapability>) -> ControllerIdentity {
        let credentials = &self.service.credentials;
        let (_, code) = credentials
            .create_enrollment(None, Duration::minutes(10))
            .unwrap();
        let request = crate::auth::pop::signed_enrollment_request(
            code.expose(),
            &crate::auth::pop::ControllerKey::generate(),
        );
        let record = credentials
            .redeem_enrollment(
                &request.enrollment_code,
                &request.public_key,
                &request.proof,
            )
            .unwrap()
            .unwrap();
        let identity = ControllerIdentity {
            controller_id: record.controller_id,
        };
        self.service
            .heartbeat(
                &identity,
                HeartbeatRequest {
                    image_capability: capability,
                    ..HeartbeatRequest::default()
                },
            )
            .unwrap();
        identity
    }

    fn lease(&self, identity: &ControllerIdentity) {
        self.service
            .control_plane()
            .acquire_lease(&identity.controller_id, Duration::minutes(10))
            .unwrap();
    }

    /// A controller on `capability` that holds the lease.
    fn holder(&self, capability: Option<ImageCapability>) -> ControllerIdentity {
        let identity = self.controller(capability);
        self.lease(&identity);
        identity
    }

    fn set(
        &self,
        runtime: SecretRuntime,
        name: &str,
        value: &str,
    ) -> tokio::task::JoinHandle<
        Result<narsor_protocol::controller::SecretChangeView, SecretRequestError>,
    > {
        let service = Arc::clone(&self.service);
        let (name, value) = (name.to_string(), SecretValue::new(value));
        tokio::spawn(async move { service.set_secret(runtime, &name, value).await })
    }

    /// The requests `identity` claims once one waits.
    async fn claim(
        &self,
        identity: &ControllerIdentity,
    ) -> Vec<narsor_protocol::controller::SecretRequest> {
        for _ in 0..200 {
            let claimed = self
                .service
                .claim_secret_requests(identity)
                .unwrap()
                .requests;
            if !claimed.is_empty() {
                return claimed;
            }
            tokio::time::sleep(StdDuration::from_millis(10)).await;
        }
        panic!("no secret request was queued");
    }

    async fn commands(
        &self,
        identity: &ControllerIdentity,
        since: Option<u64>,
        wait_secs: u64,
    ) -> narsor_protocol::controller::CommandsResponse {
        self.service
            .wait_for_commands(
                identity,
                CommandsQuery {
                    wait_secs: Some(wait_secs),
                    since,
                },
            )
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_set_on_kubernetes_waits_for_the_controller_and_returns_its_outcome() {
    let fx = Fx::new();
    let holder = fx.holder(kubernetes());

    let owner = fx.set(SecretRuntime::Runner, "gitlab-token", "MARKER-1f2e");
    let claimed = fx.claim(&holder).await;

    assert_eq!(
        claimed
            .iter()
            .map(|request| &request.op)
            .collect::<Vec<_>>(),
        vec![&SecretOp::Set {
            runtime: SecretRuntime::Runner,
            name: "gitlab-token".into(),
            value: SecretValue::new("MARKER-1f2e"),
        }]
    );
    assert!(
        fx.service
            .claim_secret_requests(&holder)
            .unwrap()
            .requests
            .is_empty(),
        "a claimed request is not delivered twice"
    );
    assert!(!owner.is_finished(), "the owner waits for the outcome");
    fx.service
        .finish_secret_request(
            &holder,
            &claimed[0].id,
            SecretOutcome::Stored {
                store: "Secret ns/team-secrets".into(),
            },
        )
        .unwrap();
    let view = owner.await.unwrap().unwrap();
    assert_eq!(view.store, "Secret ns/team-secrets");
    assert_eq!(view.name, "gitlab-token");
    assert!(
        !fx.root.join("automation-secrets").exists(),
        "the server writes nothing for a Kubernetes backend"
    );
}

#[tokio::test]
async fn a_waiting_commands_long_poll_ends_at_once_only_for_a_request_it_was_not_told_of() {
    let fx = Fx::new();
    let holder = fx.holder(kubernetes());
    let full = fx.commands(&holder, None, 0).await;
    assert!(!full.secret_requests);

    let started = std::time::Instant::now();
    let poll = {
        let service = Arc::clone(&fx.service);
        let holder = holder.clone();
        tokio::spawn(async move {
            service
                .wait_for_commands(
                    &holder,
                    CommandsQuery {
                        wait_secs: Some(20),
                        since: Some(full.cursor),
                    },
                )
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(StdDuration::from_millis(50)).await;
    let _owner = fx.set(SecretRuntime::Runner, "gh", "value");
    let woken = poll.await.unwrap();
    assert!(started.elapsed() < StdDuration::from_secs(5));
    assert!(woken.secret_requests);
    assert!(woken.commands.is_empty());

    // A controller that ignores the flag is not answered at once again,
    // but every read still carries the flag.
    let again = tokio::time::timeout(
        StdDuration::from_millis(500),
        fx.commands(&holder, Some(woken.cursor), 1),
    )
    .await;
    assert!(again.is_err(), "the second read waits for its wait_secs");
    let full = fx.commands(&holder, None, 0).await;
    assert!(full.secret_requests);
}

#[tokio::test]
async fn an_automation_secret_on_a_local_backend_is_written_by_the_server() {
    let fx = Fx::new();
    let holder = fx.holder(docker());

    let view = fx
        .set(SecretRuntime::Automation, "tok", "value")
        .await
        .unwrap()
        .unwrap();

    let dir = fx.root.join("automation-secrets");
    assert_eq!(std::fs::read_to_string(dir.join("tok")).unwrap(), "value");
    assert!(
        view.store.contains(&dir.display().to_string()),
        "{}",
        view.store
    );
    assert!(fx
        .service
        .claim_secret_requests(&holder)
        .unwrap()
        .requests
        .is_empty());

    let listing = {
        let service = Arc::clone(&fx.service);
        tokio::spawn(async move { service.list_secrets().await })
    };
    let claimed = fx.claim(&holder).await;
    assert_eq!(claimed[0].op, SecretOp::List);
    fx.service
        .finish_secret_request(
            &holder,
            &claimed[0].id,
            SecretOutcome::Listed {
                runner: SecretListing {
                    store: "the token store".into(),
                    names: vec!["gh".into()],
                    problem: None,
                },
                automation: None,
            },
        )
        .unwrap();
    let view = listing.await.unwrap().unwrap();
    let names: Vec<_> = view
        .stored
        .iter()
        .map(|stored| (stored.runtime, stored.name.as_str()))
        .collect();
    assert_eq!(
        names,
        vec![
            (SecretRuntime::Runner, "gh"),
            (SecretRuntime::Automation, "tok")
        ]
    );

    let removed = Arc::clone(&fx.service)
        .remove_secret(SecretRuntime::Automation, "tok")
        .await
        .unwrap();
    assert!(removed.store.contains("automation-secrets"));
    assert!(!dir.join("tok").exists());
}

#[tokio::test]
async fn a_local_list_still_names_the_automations_when_the_controller_part_fails() {
    // (controller answer, or None when it sends none in time; text of the problem)
    let cases = [
        (
            Some(SecretOutcome::Failed {
                message: "the token store could not be read".into(),
            }),
            "the token store could not be read",
        ),
        (None, "no list in time"),
    ];
    for (answer, problem) in cases {
        let fx = Fx::with_timeout(StdDuration::from_millis(500));
        let holder = fx.holder(docker());
        fx.set(SecretRuntime::Automation, "tok", "value")
            .await
            .unwrap()
            .unwrap();

        let listing = {
            let service = Arc::clone(&fx.service);
            tokio::spawn(async move { service.list_secrets().await })
        };
        if let Some(answer) = answer {
            let claimed = fx.claim(&holder).await;
            fx.service
                .finish_secret_request(&holder, &claimed[0].id, answer)
                .unwrap();
        }
        let view = listing.await.unwrap().unwrap();

        let names: Vec<_> = view
            .stored
            .iter()
            .map(|stored| (stored.runtime, stored.name.as_str()))
            .collect();
        assert_eq!(names, vec![(SecretRuntime::Automation, "tok")]);
        let runner = view
            .stores
            .iter()
            .find(|store| store.runtime == SecretRuntime::Runner)
            .unwrap();
        assert!(
            runner
                .problem
                .as_deref()
                .is_some_and(|text| text.contains(problem)),
            "{runner:?}"
        );
    }
}

#[tokio::test]
async fn a_request_queued_before_a_controller_holds_the_lease_completes_when_one_claims_it() {
    let fx = Fx::new();
    let controller = fx.controller(kubernetes());

    let owner = fx.set(SecretRuntime::Automation, "npm", "value");
    tokio::time::sleep(StdDuration::from_millis(100)).await;
    assert!(
        fx.service.claim_secret_requests(&controller).is_err(),
        "no claim without the lease"
    );
    fx.lease(&controller);
    let claimed = fx.claim(&controller).await;
    fx.service
        .finish_secret_request(
            &controller,
            &claimed[0].id,
            SecretOutcome::Stored {
                store: "Secret ns/narsor-observer-secrets".into(),
            },
        )
        .unwrap();

    assert_eq!(
        owner.await.unwrap().unwrap().store,
        "Secret ns/narsor-observer-secrets"
    );
}

#[tokio::test]
async fn no_reported_capability_gives_controller_unavailable() {
    let fx = Fx::new();
    let holder = fx.holder(None);

    let error = fx
        .set(SecretRuntime::Runner, "gh", "value")
        .await
        .unwrap()
        .unwrap_err();

    assert!(
        matches!(
            error,
            SecretRequestError::Protocol(ProtocolError::Conflict { code, .. })
                if code == CONTROLLER_UNAVAILABLE
        ),
        "{error:?}"
    );
    assert!(fx
        .service
        .claim_secret_requests(&holder)
        .unwrap()
        .requests
        .is_empty());
}

#[tokio::test]
async fn an_unanswered_request_times_out_and_is_dropped() {
    let fx = Fx::with_timeout(StdDuration::from_millis(300));
    let holder = fx.holder(kubernetes());

    let unclaimed = fx.set(SecretRuntime::Runner, "a", "value").await.unwrap();
    assert!(
        matches!(
            unclaimed,
            Err(SecretRequestError::TimedOut { claimed: false })
        ),
        "{unclaimed:?}"
    );
    assert!(fx
        .service
        .claim_secret_requests(&holder)
        .unwrap()
        .requests
        .is_empty());

    let owner = fx.set(SecretRuntime::Runner, "b", "value");
    let claimed = fx.claim(&holder).await;
    let answer = owner.await.unwrap();
    assert!(
        matches!(answer, Err(SecretRequestError::TimedOut { claimed: true })),
        "{answer:?}"
    );
    assert!(matches!(
        fx.service.finish_secret_request(
            &holder,
            &claimed[0].id,
            SecretOutcome::Stored {
                store: "late".into()
            }
        ),
        Err(ProtocolError::NotFound)
    ));
}

#[tokio::test]
async fn only_the_claiming_controller_may_finish_a_request() {
    let fx = Fx::new();
    let holder = fx.holder(kubernetes());
    let other = fx.controller(kubernetes());

    let owner = fx.set(SecretRuntime::Runner, "gh", "value");
    let claimed = fx.claim(&holder).await;
    let stored = SecretOutcome::Stored {
        store: "Secret ns/narsor-task-secrets".into(),
    };

    assert!(matches!(
        fx.service
            .finish_secret_request(&other, &claimed[0].id, stored.clone()),
        Err(ProtocolError::NotFound)
    ));
    tokio::time::sleep(StdDuration::from_millis(50)).await;
    assert!(!owner.is_finished(), "the owner still waits");
    fx.service
        .finish_secret_request(&holder, &claimed[0].id, stored)
        .unwrap();
    assert!(owner.await.unwrap().is_ok());
}
