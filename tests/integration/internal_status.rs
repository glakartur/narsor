//! `GET /internal/v1/bootstrap-status` (plan C, Task 3): the claim code and
//! the bootstrap controller's state, for the platform admin, behind the
//! per-instance gateway secret.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use narsor_engine::auth::{
    ControllerKey, OidcIdentity, OidcSettings, OidcVerifier, OwnerStore, StartupOwnership,
};
use narsor_engine::controller_protocol::wire::AcquireLeaseRequest;
use narsor_engine::controller_protocol::{ControllerIdentity, ProtocolService};
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::internal::{BootstrapState, BootstrapStatus, OwnerIdentity, SleepStatus};
use narsor_server::auth_gate::NetworkAuth;
use narsor_server::bootstrap::{register, BootstrapPlan};
use narsor_server::gateway_secret::GatewaySecret;
use narsor_server::internal_status::{routes, sleep_status_routes, InternalStatusState};

const ISSUER: &str = "https://issuer.example";
const CODE: &str = "nse.enr-0123456789abcdef0123456789abcdef.0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PATH: &str = "/internal/v1/bootstrap-status";

struct Instance {
    url: String,
    control: Arc<ProtocolService>,
    auth: Arc<NetworkAuth>,
    claim_code: String,
    root: PathBuf,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// An unclaimed instance with the backend `k8s` bootstrapped from a code
/// file, its status routes served with `secret_file`.
async fn instance(secret_file: Option<&str>) -> Instance {
    let root = std::env::temp_dir().join(format!("narsor-status-{}", uuid::Uuid::new_v4()));
    let state = root.join("state");
    fs::create_dir_all(&state).expect("state root");
    narsor_engine::environment::EnvironmentCatalog::new(&state)
        .save_backend(&crate::environment_support::backend("k8s"))
        .expect("register the backend");
    let control = Arc::new(ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(&state)),
        crate::environment_support::seeded_resolver(&state),
    ));
    let (owners, startup) = OwnerStore::open(&ServerStatePaths::new(&state), ISSUER, None)
        .expect("open the owner store");
    let StartupOwnership::Unclaimed { code, .. } = startup else {
        panic!("a fresh instance is unclaimed");
    };
    let verifier = OidcVerifier::new(OidcSettings::new(ISSUER, "narsor")).expect("verifier");
    let auth = Arc::new(NetworkAuth::new(verifier, owners));

    let code_file = root.join("code");
    fs::write(&code_file, CODE).expect("write the code");
    let report = register(
        &control,
        &BootstrapPlan {
            backend: "k8s".to_string(),
            name: Some("narsor-controller".to_string()),
            code_file,
        },
    );
    let secret_path = secret_file.map(|contents| {
        let path = root.join("gateway-secret");
        fs::write(&path, contents).expect("write the secret");
        path
    });
    let secret = Arc::new(GatewaySecret::new(secret_path));
    let router = routes(
        InternalStatusState {
            control: Arc::clone(&control),
            auth: Arc::clone(&auth),
            bootstrap: Some(report),
        },
        Arc::clone(&secret),
    )
    .merge(sleep_status_routes(
        Arc::clone(&control),
        Arc::clone(&auth),
        secret,
        true,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, router).await.expect("serve") });
    Instance {
        url,
        control,
        auth,
        claim_code: code.expose().to_string(),
        root,
    }
}

async fn get(instance: &Instance, bearer: Option<&str>) -> reqwest::Response {
    get_at(instance, PATH, bearer).await
}

async fn get_at(instance: &Instance, path: &str, bearer: Option<&str>) -> reqwest::Response {
    let mut request = reqwest::Client::new().get(format!("{}{path}", instance.url));
    if let Some(bearer) = bearer {
        request = request.header("Authorization", bearer);
    }
    request.send().await.expect("request")
}

async fn status(instance: &Instance) -> BootstrapStatus {
    let response = get(instance, Some("Bearer s3cret")).await;
    assert_eq!(response.status(), 200);
    response.json().await.expect("a bootstrap status")
}

fn state_of(status: &BootstrapStatus) -> BootstrapState {
    status
        .controller
        .as_ref()
        .expect("a bootstrap controller")
        .state
}

#[tokio::test]
async fn the_bootstrap_status_needs_the_gateway_secret() {
    for (secret, header, expected) in [
        (None, Some("Bearer s3cret"), 404),
        (Some("s3cret"), None, 401),
        (Some("s3cret"), Some("Bearer wrong"), 401),
        (Some("s3cret\n"), Some("Bearer s3cret"), 200),
        (Some(""), Some("Bearer "), 503),
    ] {
        let instance = instance(secret).await;
        let response = get(&instance, header).await;
        assert_eq!(response.status(), expected, "{secret:?} {header:?}");
    }
}

#[tokio::test]
async fn the_bootstrap_status_follows_claim_and_enrollment() {
    let instance = instance(Some("s3cret")).await;
    let before = status(&instance).await;
    assert!(!before.claimed);
    assert_eq!(
        before.claim_code.as_deref(),
        Some(instance.claim_code.as_str())
    );
    assert_eq!(state_of(&before), BootstrapState::Waiting);

    let enrolled = instance
        .control
        .enroll(narsor_engine::auth::pop::signed_enrollment_request(
            CODE,
            &ControllerKey::generate(),
        ))
        .expect("the bootstrap code enrolls");
    assert_eq!(state_of(&status(&instance).await), BootstrapState::Enrolled);
    let identity = ControllerIdentity {
        controller_id: enrolled.controller_id,
        backend_id: enrolled.backend_id,
    };
    instance
        .control
        .acquire_lease(&identity, AcquireLeaseRequest::default())
        .expect("take the lease");
    assert_eq!(state_of(&status(&instance).await), BootstrapState::Ready);

    instance
        .auth
        .owners()
        .claim(&OidcIdentity::new(ISSUER, "alice"), &instance.claim_code)
        .expect("claim");
    let after = status(&instance).await;
    assert!(after.claimed);
    assert_eq!(after.claim_code, None);
}

#[tokio::test]
async fn sleep_status_needs_the_gateway_secret() {
    const SLEEP: &str = narsor_protocol::internal::SLEEP_STATUS_PATH;
    let instance = instance(Some("s3cret")).await;
    for header in [None, Some("Bearer wrong")] {
        let response = get_at(&instance, SLEEP, header).await;
        assert_eq!(response.status(), 401, "{header:?}");
    }
    let sleep_status = || async {
        let response = get_at(&instance, SLEEP, Some("Bearer s3cret")).await;
        assert_eq!(response.status(), 200);
        response
            .json::<SleepStatus>()
            .await
            .expect("a sleep status")
    };
    assert_eq!(
        sleep_status().await,
        SleepStatus::Idle {
            until: None,
            owner: None,
            claimed: false
        }
    );

    instance
        .auth
        .owners()
        .claim(&OidcIdentity::new(ISSUER, "alice"), &instance.claim_code)
        .expect("claim");
    assert_eq!(
        sleep_status().await,
        SleepStatus::Idle {
            until: None,
            owner: Some(OwnerIdentity {
                iss: ISSUER.to_string(),
                sub: "alice".to_string()
            }),
            claimed: true
        }
    );

    let owner = narsor_engine::orchestration::OwnerRef::new("oidc:https://issuer.example#alice");
    let task = crate::gate_support::queued_task(&instance.control, "task-1", &owner);
    crate::gate_support::running(&instance.control, &task);
    assert_eq!(sleep_status().await, SleepStatus::Busy);
}
