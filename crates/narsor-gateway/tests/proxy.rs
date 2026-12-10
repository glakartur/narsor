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
        _ => ([("set-cookie", "session=x; Path=/")], "ok").into_response(),
    }
}

async fn ready(axum::extract::State(upstream): axum::extract::State<Arc<Upstream>>) -> StatusCode {
    match *upstream.ready_at.lock().unwrap() {
        Some(at) if Instant::now() >= at => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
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
        kube.set_state(NS, "owner-sub", "alice");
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
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert!(response.headers().get("set-cookie").is_none());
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
    assert!(seen[0].headers.get("x-forwarded-for").is_none());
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

    let response = gateway.get("/u/alice/refuse").send().await.unwrap();

    assert_eq!(response.status(), 401);
    drop(response);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fleet.last_request_at("alice"), Some(before));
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
