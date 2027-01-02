//! The listeners of a network-mode server: which routes each one serves,
//! and that only the public one checks the TLS proxy.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use narsor_engine::auth::owner::{OwnerConfig, OwnerStore};
use narsor_engine::auth::{parse_proxy, CorsPolicy, OidcSettings, OidcVerifier, ProxyPolicy};
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_server::api::{serve, ApiHandle, ApiServices, ServerSecurity};
use narsor_server::auth_gate::NetworkAuth;

/// What a request must get back.
#[derive(Debug, Clone, Copy)]
enum Expect {
    Status(u16),
    /// The route exists and the proxy check let it through: its own gate
    /// answers, with anything but `403` or `404`.
    Served,
}
use Expect::{Served, Status};

/// A temporary directory that deletes itself.
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    handle: ApiHandle,
    _root: TempRoot,
}

impl Server {
    fn addr(&self) -> SocketAddr {
        self.handle.addr()
    }

    fn internal_addr(&self) -> Option<SocketAddr> {
        self.handle.internal_addr()
    }
}

fn loopback0() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

async fn network_server(internal_bind: Option<SocketAddr>) -> Server {
    network_server_with(internal_bind, false).await
}

async fn network_server_with(
    internal_bind: Option<SocketAddr>,
    local_controller_listener: bool,
) -> Server {
    let root =
        TempRoot(std::env::temp_dir().join(format!("narsor-listeners-{}", uuid::Uuid::new_v4())));
    let (catalog, state) = (root.0.join("catalog"), root.0.join("state"));
    fs::create_dir_all(&catalog).unwrap();
    fs::create_dir_all(&state).unwrap();
    let handle = serve(
        ApiServices {
            control: Some(Arc::new(control_plane(&state))),
            local_controller_listener,
            ..ApiServices::default()
        },
        ServerSecurity::Network {
            bind: loopback0(),
            internal_bind,
            auth: Arc::new(network_auth(&state)),
            proxy: ProxyPolicy {
                trusted: vec![parse_proxy("127.0.0.1/32").unwrap()],
            },
            cors: CorsPolicy::deny(),
        },
    )
    .await
    .expect("the server starts");
    Server {
        handle,
        _root: root,
    }
}

fn control_plane(state: &Path) -> ProtocolService {
    ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(state)),
        crate::environment_support::seeded_resolver(state),
    )
}

fn network_auth(state: &Path) -> NetworkAuth {
    let issuer = "https://issuer.example";
    let verifier = OidcVerifier::new(OidcSettings::new(issuer, "narsor")).unwrap();
    let (owners, _) =
        OwnerStore::open(&ServerStatePaths::new(state), issuer, &OwnerConfig::None).unwrap();
    NetworkAuth::new(verifier, owners)
}

async fn send(addr: SocketAddr, method: &str, path: &str, proxied: bool) -> u16 {
    let client = reqwest::Client::new();
    let mut request = client.request(method.parse().unwrap(), format!("http://{addr}{path}"));
    if proxied {
        request = request.header("X-Forwarded-Proto", "https");
    }
    if method == "POST" {
        request = request
            .header("Content-Type", "application/json")
            .body("{}");
    }
    request
        .send()
        .await
        .expect("the request is sent")
        .status()
        .as_u16()
}

async fn check(cases: &[(SocketAddr, &str, &str, bool, Expect)]) {
    for &(addr, method, path, proxied, expected) in cases {
        let status = send(addr, method, path, proxied).await;
        let ok = match expected {
            Status(want) => status == want,
            Served => status != 403 && status != 404,
        };
        assert!(
            ok,
            "{method} {path} on {addr} (proxied: {proxied}): got {status}, expected {expected:?}"
        );
    }
}

#[tokio::test]
async fn each_listener_serves_only_its_own_routes() {
    let server = network_server(Some(loopback0())).await;
    let public = server.addr();
    let internal = server.internal_addr().expect("an internal listener");
    check(&[
        // The public listener: owner and auth routes, and the controller and
        // runner routes for controllers outside the cluster (§14), all
        // behind the proxy check. Never the observer or internal routes.
        (public, "GET", "/internal/v1/ready", true, Status(404)),
        (
            public,
            "POST",
            "/observer/v1/worker/claim",
            true,
            Status(404),
        ),
        (public, "POST", "/controller/v1/heartbeat", true, Served),
        (public, "GET", "/controller/v1/task-egress", true, Served),
        (
            public,
            "POST",
            "/controller/v1/secret-requests/claim",
            true,
            Served,
        ),
        (
            public,
            "POST",
            "/controller/v1/secret-requests/secret-1/result",
            true,
            Served,
        ),
        (public, "GET", "/runner/v1/poll", true, Served),
        (
            public,
            "POST",
            "/controller/v1/heartbeat",
            false,
            Status(403),
        ),
        (public, "GET", "/auth/v1/whoami", true, Status(401)),
        (public, "GET", "/auth/v1/whoami", false, Status(403)),
        // The internal listener: machine routes and readiness, no proxy
        // check, no owner routes.
        (internal, "GET", "/internal/v1/ready", false, Status(200)),
        (internal, "POST", "/controller/v1/heartbeat", false, Served),
        (internal, "GET", "/controller/v1/task-egress", false, Served),
        (
            internal,
            "POST",
            "/controller/v1/secret-requests/claim",
            false,
            Served,
        ),
        (internal, "GET", "/runner/v1/poll", false, Served),
        (internal, "POST", "/observer/v1/worker/claim", false, Served),
        (internal, "GET", "/control/v1/tasks", false, Status(404)),
        // The approval of the catalogue is the owner's, and only here.
        (public, "GET", "/control/v1/catalogue", true, Status(401)),
        (
            public,
            "GET",
            "/control/v1/catalogue/versions/1",
            true,
            Status(401),
        ),
        (
            public,
            "POST",
            "/control/v1/catalogue/versions",
            true,
            Status(401),
        ),
        (
            public,
            "POST",
            "/control/v1/catalogue/restore",
            true,
            Status(401),
        ),
        (internal, "GET", "/control/v1/catalogue", false, Status(404)),
        (
            internal,
            "GET",
            "/control/v1/catalogue/versions/1",
            false,
            Status(404),
        ),
        (
            internal,
            "POST",
            "/control/v1/catalogue/versions",
            false,
            Status(404),
        ),
        (
            internal,
            "POST",
            "/control/v1/catalogue/restore",
            false,
            Status(404),
        ),
        (internal, "GET", "/auth/v1/whoami", false, Status(404)),
        // The task egress settings are the owner's, and only here.
        (public, "GET", "/control/v1/task-egress", true, Status(401)),
        (public, "PUT", "/control/v1/task-egress", true, Status(401)),
        (
            internal,
            "GET",
            "/control/v1/task-egress",
            false,
            Status(404),
        ),
        (
            internal,
            "PUT",
            "/control/v1/task-egress",
            false,
            Status(404),
        ),
        (
            public,
            "GET",
            "/control/v1/task-egress/attempts",
            true,
            Status(401),
        ),
        (
            internal,
            "GET",
            "/control/v1/task-egress/attempts",
            false,
            Status(404),
        ),
        // The owner's secrets, only here.
        (public, "GET", "/control/v1/secrets", true, Status(401)),
        (
            public,
            "PUT",
            "/control/v1/secrets/runner/gh",
            true,
            Status(401),
        ),
        (
            public,
            "DELETE",
            "/control/v1/secrets/runner/gh",
            true,
            Status(401),
        ),
        (internal, "GET", "/control/v1/secrets", false, Status(404)),
        (
            internal,
            "PUT",
            "/control/v1/secrets/runner/gh",
            false,
            Status(404),
        ),
        // A task Pod's egress filter reports its blocked attempts on both,
        // as the runner routes are: its own gate answers.
        (public, "POST", "/egress-filter/v1/attempts", true, Served),
        (
            internal,
            "POST",
            "/egress-filter/v1/attempts",
            false,
            Served,
        ),
    ])
    .await;
}

#[tokio::test]
async fn without_an_internal_listener_one_listener_serves_everything_behind_the_proxy_check() {
    let server = network_server(None).await;
    assert_eq!(server.internal_addr(), None);
    let public = server.addr();
    check(&[
        (public, "POST", "/controller/v1/heartbeat", true, Served),
        (public, "POST", "/observer/v1/worker/claim", true, Served),
        (
            public,
            "POST",
            "/controller/v1/heartbeat",
            false,
            Status(403),
        ),
        (public, "GET", "/internal/v1/ready", true, Status(404)),
    ])
    .await;
}

#[tokio::test]
async fn the_local_controller_gets_a_loopback_listener_of_its_own_with_machine_routes_only() {
    // The internal listener on every interface: the controller's listener
    // is still on loopback.
    let server = network_server_with(Some(SocketAddr::from(([0, 0, 0, 0], 0))), true).await;
    let own = server
        .handle
        .local_controller_addr()
        .expect("a listener for the local controller");
    assert!(own.ip().is_loopback(), "{own}");
    assert_ne!(Some(own), server.internal_addr());
    check(&[
        // No proxy check: the controller and its runners connect directly.
        (own, "POST", "/controller/v1/heartbeat", false, Served),
        (own, "GET", "/controller/v1/task-egress", false, Served),
        (
            own,
            "POST",
            "/controller/v1/secret-requests/claim",
            false,
            Served,
        ),
        (own, "GET", "/runner/v1/poll", false, Served),
        // The automation worker of a controller that runs it in Docker.
        (own, "POST", "/observer/v1/worker/claim", false, Served),
        (own, "GET", "/internal/v1/ready", false, Status(404)),
        (own, "GET", "/control/v1/tasks", false, Status(404)),
        (own, "GET", "/control/v1/secrets", false, Status(404)),
        (own, "GET", "/control/v1/catalogue", false, Status(404)),
        (
            own,
            "POST",
            "/control/v1/catalogue/versions",
            false,
            Status(404),
        ),
        (own, "GET", "/auth/v1/whoami", false, Status(404)),
        // The egress filter runs in Kubernetes task Pods only.
        (
            own,
            "POST",
            "/egress-filter/v1/attempts",
            false,
            Status(404),
        ),
    ])
    .await;

    let without = network_server(None).await;
    assert_eq!(without.handle.local_controller_addr(), None);
}
