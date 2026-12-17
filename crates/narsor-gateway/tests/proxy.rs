//! The proxy end to end: a fake instance server (public and internal
//! listener) on loopback, a fake issuer and an in-memory cluster.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use clap::Parser as _;
use futures::StreamExt as _;
use narsor_auth::testing::FakeIssuer;
use narsor_gateway::decision::Timing;
use narsor_gateway::fleet::Fleet;
use narsor_gateway::instance_api::{HttpInstanceApi, InstanceApi};
use narsor_gateway::kube::{KubeApi, MemoryKube};
use narsor_gateway::proxy::{router, GatewayState};
use narsor_gateway::settings::{Args, GatewaySettings};
use narsor_gateway::supervisor::Supervisor;

const NS: &str = "narsor-u-alice";
const AUDIENCE: &str = "narsor";

/// One request the instance's public listener got.
#[derive(Debug, Clone)]
struct Seen {
    target: String,
    headers: HeaderMap,
}

#[derive(Default)]
struct Upstream {
    seen: Mutex<Vec<Seen>>,
    ready_at: Mutex<Option<Instant>>,
    sleep_status: Mutex<Option<serde_json::Value>>,
}

impl Upstream {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn ready_after(&self, delay: Option<Duration>) {
        *self.ready_at.lock().unwrap() = delay.map(|delay| Instant::now() + delay);
    }
}

async fn public(
    axum::extract::State(upstream): axum::extract::State<Arc<Upstream>>,
    request: axum::extract::Request,
) -> Response {
    let target = request.uri().path_and_query().unwrap().as_str().to_string();
    upstream.seen.lock().unwrap().push(Seen {
        target: target.clone(),
        headers: request.headers().clone(),
    });
    match request.uri().path() {
        "/events" => {
            let frames = futures::stream::once(async {
                Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"data: hello\n\n"))
            })
            .chain(futures::stream::pending());
            (
                [("content-type", "text/event-stream")],
                Body::from_stream(frames),
            )
                .into_response()
        }
        "/refuse" => StatusCode::UNAUTHORIZED.into_response(),
        "/missing" => StatusCode::NOT_FOUND.into_response(),
        _ => (
            [
                ("set-cookie", "session=x; Path=/"),
                ("service-worker-allowed", "/"),
            ],
            "ok",
        )
            .into_response(),
    }
}

async fn ready(axum::extract::State(upstream): axum::extract::State<Arc<Upstream>>) -> StatusCode {
    match *upstream.ready_at.lock().unwrap() {
        Some(at) if Instant::now() >= at => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn sleep_status(
    axum::extract::State(upstream): axum::extract::State<Arc<Upstream>>,
) -> Response {
    match upstream.sleep_status.lock().unwrap().clone() {
        Some(status) => axum::Json(status).into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn serve(router: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    port
}

struct Gateway {
    url: String,
    issuer: FakeIssuer,
    kube: Arc<MemoryKube>,
    upstream: Arc<Upstream>,
    state: Arc<GatewayState>,
}

impl Gateway {
    /// A gateway in front of alice's instance, both Deployments at
    /// `replicas`, owned by alice.
    async fn start(replicas: u32, extra: &[&str]) -> Gateway {
        Self::start_owned(replicas, extra, None).await
    }

    /// Like [`Gateway::start`], owned by an `every_request` rule: every
    /// token whose verified `email` is `email`.
    async fn start_with_email_rule(replicas: u32, email: &str) -> Gateway {
        Self::start_owned(replicas, &[], Some(email)).await
    }

    async fn start_owned(replicas: u32, extra: &[&str], email_rule: Option<&str>) -> Gateway {
        let issuer = FakeIssuer::start().await;
        let upstream = Arc::new(Upstream::default());
        let public_port = serve(
            Router::new()
                .fallback(public)
                .with_state(Arc::clone(&upstream)),
        )
        .await;
        let internal_port = serve(
            Router::new()
                .route("/internal/v1/ready", get(ready))
                .route("/internal/v1/sleep-status", get(sleep_status))
                .with_state(Arc::clone(&upstream)),
        )
        .await;
        let public_port = public_port.to_string();
        let internal_port = internal_port.to_string();
        let issuer_url = issuer.issuer();
        let mut argv = vec![
            "narsor-gateway",
            "--oidc-issuer",
            &issuer_url,
            "--oidc-audience",
            AUDIENCE,
            "--public-port",
            &public_port,
            "--internal-port",
            &internal_port,
            "--upstream-template",
            "http://127.0.0.1:{port}",
        ];
        if !extra.contains(&"--route-mode") {
            argv.extend_from_slice(&["--route-mode", "path"]);
        }
        if !extra.contains(&"--trusted-proxies") {
            argv.extend_from_slice(&["--trusted-proxies", "127.0.0.0/8"]);
        }
        argv.extend_from_slice(extra);
        let settings = GatewaySettings::from_args(Args::try_parse_from(argv).unwrap()).unwrap();

        let kube = Arc::new(MemoryKube::default());
        kube.set_registry("alice", NS);
        kube.set_deployment(NS, "narsor-server", replicas);
        kube.set_deployment(NS, "narsor-controller", replicas);
        kube.set_secret(NS, "s3cret");
        kube.set_state(NS, "owner-iss", &issuer.issuer());
        match email_rule {
            None => kube.set_state(NS, "owner-sub", "alice"),
            Some(email) => {
                kube.set_state(NS, "owner-claim", "email");
                kube.set_state(NS, "owner-value", email);
                *upstream.sleep_status.lock().unwrap() = Some(serde_json::json!({
                    "state": "idle",
                    "until": null,
                    "owner": null,
                    "claimed": true,
                    "owner_rule": {"iss": issuer.issuer(), "claim": "email", "value": email},
                }));
            }
        }
        let api =
            HttpInstanceApi::new(&settings.upstream_template, settings.internal_port).unwrap();
        let supervisor = Supervisor::new(
            Fleet::default(),
            Arc::clone(&kube) as Arc<dyn KubeApi>,
            Arc::new(api) as Arc<dyn InstanceApi>,
            Timing::default(),
            true,
        );
        supervisor.tick(chrono::Utc::now()).await;
        let state = Arc::new(GatewayState::new(settings, supervisor).unwrap());
        let port = serve(router(Arc::clone(&state))).await;
        Gateway {
            url: format!("http://127.0.0.1:{port}"),
            issuer,
            kube,
            upstream,
            state,
        }
    }

    fn token(&self, sub: &str) -> String {
        self.issuer.token(sub, AUDIENCE, chrono::Duration::hours(1))
    }

    /// A token of `sub` with a verified `email`.
    fn token_with_email(&self, sub: &str, email: &str) -> String {
        self.issuer.token_with_claims(
            sub,
            AUDIENCE,
            chrono::Duration::hours(1),
            serde_json::json!({"email": email, "email_verified": true}),
        )
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .get(format!("{}{path}", self.url))
            .header("X-Forwarded-Proto", "https")
    }
}

#[tokio::test]
async fn an_awake_instance_is_proxied_with_its_prefix_stripped() {
    let gateway = Gateway::start(1, &[]).await;
    let token = gateway.token("alice");

    let response = gateway
        .get("/u/alice/control/v1/tasks?archived=true")
        .header("X-Forwarded-Proto", "HTTPS, https")
        .header("X-Forwarded-For", "6.6.6.6")
        .header("Forwarded", "for=6.6.6.6;proto=https")
        .header("X-Real-IP", "6.6.6.6")
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert!(response.headers().get("set-cookie").is_none());
    assert!(response.headers().get("service-worker-allowed").is_none());
    assert_eq!(
        response.headers()["content-security-policy"],
        "worker-src 'none'"
    );
    let seen = gateway.upstream.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].target, "/control/v1/tasks?archived=true");
    assert_eq!(
        seen[0].headers["authorization"],
        format!("Bearer {token}").as_str()
    );
    let protos: Vec<_> = seen[0]
        .headers
        .get_all("x-forwarded-proto")
        .iter()
        .collect();
    assert_eq!(protos, ["https"]);
    for header in ["x-forwarded-for", "forwarded", "x-real-ip"] {
        assert!(seen[0].headers.get(header).is_none(), "{header}");
    }
}

#[tokio::test]
async fn an_event_stream_flows_through_unbuffered_and_counts_as_a_connection() {
    let gateway = Gateway::start(1, &[]).await;
    let fleet = gateway.state.supervisor().fleet().clone();

    let response = gateway.get("/u/alice/events").send().await.unwrap();
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    let mut body = response.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(1), body.next())
        .await
        .expect("the first frame arrives at once")
        .unwrap()
        .unwrap();
    assert_eq!(&first[..], b"data: hello\n\n");
    assert_eq!(fleet.open_connections("alice"), 1);

    drop(body);
    let deadline = Instant::now() + Duration::from_secs(1);
    while fleet.open_connections("alice") != 0 {
        assert!(Instant::now() < deadline, "the closed stream still counts");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_sleeping_instance_wakes_only_for_its_owner() {
    let gateway = Gateway::start(0, &[]).await;
    let other = FakeIssuer::start().await;
    let refused = [
        (None, 401),
        (Some(gateway.token("bob")), 403),
        (
            Some(other.token("alice", AUDIENCE, chrono::Duration::hours(1))),
            401,
        ),
    ];
    for (token, expected) in refused {
        let mut request = gateway.get("/u/alice/control/v1/tasks");
        if let Some(token) = &token {
            request = request.bearer_auth(token);
        }
        assert_eq!(request.send().await.unwrap().status(), expected);
        assert_eq!(gateway.kube.replicas(NS, "narsor-server"), Some(0));
        assert_eq!(gateway.kube.replicas(NS, "narsor-controller"), Some(0));
    }

    gateway.upstream.ready_after(Some(Duration::from_secs(2)));
    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token("alice"))
        .header("Prefer", "wait=10")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "ok");
    assert_eq!(gateway.kube.replicas(NS, "narsor-server"), Some(1));
    assert_eq!(gateway.kube.replicas(NS, "narsor-controller"), Some(1));
}

#[tokio::test]
async fn a_sleeping_instance_with_an_owner_rule_wakes_for_any_matching_token() {
    let gateway = Gateway::start_with_email_rule(0, "alice@x").await;

    let refused = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token_with_email("alice", "alice@other"))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(gateway.kube.replicas(NS, "narsor-server"), Some(0));

    gateway.upstream.ready_after(Some(Duration::ZERO));
    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token_with_email("bob", "alice@x"))
        .header("Prefer", "wait=10")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(gateway.kube.replicas(NS, "narsor-server"), Some(1));
}

#[tokio::test]
async fn a_token_that_misses_the_owner_rule_does_not_keep_an_instance_awake() {
    let gateway = Gateway::start_with_email_rule(1, "alice@x").await;
    let fleet = gateway.state.supervisor().fleet().clone();
    let before = fleet.last_request_at("alice").unwrap();

    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token_with_email("alice", "alice@other"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drop(response.bytes().await);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fleet.last_request_at("alice"), Some(before));

    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token_with_email("bob", "alice@x"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drop(response.bytes().await);
    assert!(fleet.last_request_at("alice").unwrap() > before);
}

#[tokio::test]
async fn a_wake_slower_than_the_wait_answers_503_with_retry_after() {
    let gateway = Gateway::start(0, &[]).await;

    let started = Instant::now();
    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token("alice"))
        .header("Prefer", "wait=1")
        .send()
        .await
        .unwrap();

    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()["retry-after"], "5");
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["code"], "instance_waking");
    assert!(gateway.upstream.seen().is_empty());
    assert_eq!(gateway.kube.replicas(NS, "narsor-server"), Some(1));
    assert_eq!(gateway.kube.replicas(NS, "narsor-controller"), Some(1));
}

#[tokio::test]
async fn a_sleeping_instance_answers_its_login_configuration() {
    let gateway = Gateway::start(0, &["--oidc-client-id", "narsor-cli"]).await;

    let response = gateway
        .get("/u/alice/auth/v1/client-config")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    let config: serde_json::Value = response.json().await.unwrap();
    assert_eq!(config["client_id"], "narsor-cli");
    assert_eq!(gateway.kube.replicas(NS, "narsor-server"), Some(0));
}

#[tokio::test]
async fn refused_answers_do_not_keep_an_instance_awake() {
    let gateway = Gateway::start(1, &[]).await;
    let fleet = gateway.state.supervisor().fleet().clone();
    let before = fleet.last_request_at("alice").unwrap();

    // A refusal, a tokenless answer and a 404 are no activity of the owner.
    for (path, expected) in [
        ("/u/alice/refuse", 401),
        ("/u/alice/control/v1/tasks", 200),
        ("/u/alice/missing", 404),
    ] {
        let response = gateway.get(path).send().await.unwrap();
        assert_eq!(response.status(), expected, "{path}");
        drop(response.bytes().await);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fleet.last_request_at("alice"), Some(before));

    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token("alice"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(fleet.last_request_at("alice").unwrap() > before);
}

#[tokio::test]
async fn a_service_worker_script_is_never_fetched_through_the_gateway() {
    let gateway = Gateway::start(1, &[]).await;

    let response = gateway
        .get("/u/alice/sw.js")
        .header("Service-Worker", "script")
        .bearer_auth(gateway.token("alice"))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 403);
    assert!(gateway.upstream.seen().is_empty());
}

#[tokio::test]
async fn host_mode_routes_by_the_users_own_host() {
    let gateway = Gateway::start(
        1,
        &["--route-mode", "host", "--base-domain", "narsor.example"],
    )
    .await;

    let response = gateway
        .get("/control/v1/tasks?archived=true")
        .header("Host", "Alice.narsor.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("content-security-policy").is_none());
    assert!(response.headers().get("service-worker-allowed").is_none());
    assert_eq!(
        gateway.upstream.seen()[0].target,
        "/control/v1/tasks?archived=true"
    );

    for host in [
        "bob.narsor.example",
        "alice.evil.example",
        "x.alice.narsor.example",
    ] {
        let response = gateway
            .get("/control/v1/tasks")
            .header("Host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404, "{host}");
    }
}

#[tokio::test]
async fn a_tokenless_request_does_not_wait_for_a_wake() {
    let gateway = Gateway::start(0, &[]).await;
    // The owner starts a wake that does not finish.
    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .bearer_auth(gateway.token("alice"))
        .header("Prefer", "wait=1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);

    let started = Instant::now();
    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 503);
    assert!(response.headers().get("retry-after").is_some());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_peer_outside_the_trusted_proxies_is_refused() {
    let gateway = Gateway::start(1, &["--trusted-proxies", "10.0.0.0/8"]).await;

    let response = gateway
        .get("/u/alice/control/v1/tasks")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 403);
    assert!(gateway.upstream.seen().is_empty());
}
