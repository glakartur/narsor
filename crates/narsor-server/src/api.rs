//! The daemon-owned local HTTP API.
//!
//! TUI, CLI and web clients use this API to create, control and read tasks,
//! and for the default-agent-harness setting. The daemon drives no execution
//! itself: every task runs in a `narsor-runner` under a controller. The
//! historical rationale below predates the daemon migration.
//!
//! # Historical embedded-server rationale
//!
//! A standalone server process, a Unix socket, and caller identity (R29 in
//! the distributed-narsor brainstorm) are all M2 concerns this plan
//! deliberately does not build: see the plan's "Deferred to Follow-Up Work".
//! For M1, the only consumer is the TUI that is about to open a task view in
//! the same process, so the server is started (and stopped, implicitly, on
//! `ApiHandle` drop) as part of that process's lifetime. This also means the
//! embedded server never has to survive the TUI exiting — there is nothing
//! to leak.
//!
//! # Why loopback-only and why a random token
//!
//! The conversations this API relays can contain secrets from tool
//! results (the plan's plan-local scope: "we do not filter secrets from tool
//! results"). `127.0.0.1` keeps the socket off any network interface, but a
//! loopback port is still visible to every other local user on a shared
//! machine — hence the bearer token: a random UUID, generated fresh per
//! process, with no configuration surface and valid only for this process's
//! lifetime. The daemon hands it to its local clients through the discovery
//! file, which is written `0600` from the first byte; a client trusts that
//! file only when it is a regular file owned by the same user with no group
//! or other permission bits (`narsor_api_client::api::discovery`). The token
//! is therefore only as private as that file.
//!
//! # Reads go through the runner
//!
//! The server never reads a task's storage. A task's execution — its events,
//! its conversation — is read through the control plane from the task's
//! runner, or from a read-only runner the controller starts for a stopped
//! task (D63); its list, status and timeline come from the task records the
//! runners report to (U8). A local task is read like a task of any other
//! backend.
//!
//! # Bind address and startup failure
//!
//! By default the server binds `127.0.0.1:0` — an OS-assigned port — so that
//! several narsor processes on one machine never collide, and so tests can
//! run this server many times over without any port coordination. If the
//! bind itself fails (no loopback interface, exhausted file descriptors, ...)
//! the plan is explicit: the caller must not start silently degraded.
//! [`start`] returns an error the caller is expected to treat as fatal.
//!
//! # Trusted and network mode (U7)
//!
//! Everything above describes **trusted mode**, which stays the default.
//! [`serve`] also runs the server in **network mode** ([`ServerSecurity`]):
//! any bind address, OIDC tokens of the installation owner instead of the
//! process token, and only connections from the TLS-terminating proxies.
//! [`narsor_engine::auth`] explains both; this module only wires them in. Even a
//! hand-built trusted configuration is refused here unless its address is
//! loopback, so no caller can expose the token-only API by accident.

mod routes;

pub use narsor_api_client::api::{
    connect, ensure_daemon_running, reconnect_delay, ApiClient, ClientError, DiscoveryError,
    ServerTarget, TokenSource,
};
pub use narsor_engine::api::conversation_response_from_snapshot;
pub use narsor_protocol::api::*;

use crate::auth_gate as gate;
use crate::auth_gate::{NetworkAuth, OwnerAuth};
use crate::catalog_sets::CatalogSets;
use crate::catalogue::CatalogueStore;
use narsor_engine::auth::{CorsPolicy, ProxyPolicy};
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::launch::CatalogLaunchResolver;
use narsor_engine::persistence::DefaultHarnessSelector;
use narsor_engine::registry::BranchLister;
use narsor_engine::workflows::WorkflowResolver;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Failure to start the local API server.
#[derive(Debug)]
pub struct ApiStartError(std::io::Error);

impl ApiStartError {
    fn refused(message: impl Into<String>) -> Self {
        Self(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            message.into(),
        ))
    }
}

impl fmt::Display for ApiStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "could not start the local API server: {}", self.0)
    }
}

impl std::error::Error for ApiStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// A running local API server.
///
/// Holds the [`JoinHandle`] of the task serving requests and a channel to
/// signal it to stop. Unlike the earlier, embedded-in-the-TUI shape (U5),
/// this server is now owned by the daemon process (U2) and may outlive any
/// one client — so it is no longer torn down implicitly when a handle is
/// dropped (R10). Callers that want the server to stop must call
/// [`ApiHandle::shutdown`] explicitly; simply dropping the handle leaves the
/// server running, exactly like every other resource that isn't RAII-scoped
/// to one client's lifetime.
pub struct ApiHandle {
    addr: SocketAddr,
    internal_addr: Option<SocketAddr>,
    local_controller_addr: Option<SocketAddr>,
    token: String,
    tasks: Vec<JoinHandle<()>>,
    shutdown: watch::Sender<bool>,
}

impl ApiHandle {
    /// The address the server is listening on (`127.0.0.1:<port>`).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The address of the internal listener (network mode with
    /// `server.internal.bind`), `None` when there is none.
    pub fn internal_addr(&self) -> Option<SocketAddr> {
        self.internal_addr
    }

    /// The address of the local controller's own loopback listener
    /// ([`ApiServices::local_controller_listener`]), `None` when there is
    /// none.
    pub fn local_controller_addr(&self) -> Option<SocketAddr> {
        self.local_controller_addr
    }

    /// The bearer token every request must present — trusted mode only;
    /// empty in network mode, whose callers present OIDC tokens instead.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// A client already configured to talk to this server.
    pub fn client(&self) -> narsor_api_client::api::ApiClient {
        narsor_api_client::api::ApiClient::new(self.addr, self.token.clone())
    }

    /// Gracefully stops the server: in-flight requests are allowed to finish
    /// ([`axum::serve`]'s `with_graceful_shutdown`), then this returns once
    /// the serving task has actually ended.
    ///
    /// This is [`ApiHandle::stop_accepting`] followed by
    /// [`ApiHandle::wait_drained`] — kept as one call for a caller that
    /// doesn't need anything to happen *between* the two (every caller
    /// before the daemon's own shutdown sequence needed only this). A
    /// caller that needs new connections to stop being accepted before some
    /// other work runs (like `narsor daemon`'s own active-run drain — see
    /// the `narsor-server` process should call the two steps
    /// separately instead of this one.
    pub async fn shutdown(self) {
        self.stop_accepting();
        self.wait_drained().await;
    }

    /// Stops the server from accepting any *new* connection, immediately —
    /// wakes [`axum::serve`]'s `with_graceful_shutdown` future of every
    /// listener without waiting for anything.
    ///
    /// A [`tokio::sync::watch`] channel, not a `oneshot`: the signal has to
    /// be sendable through `&self` (this method takes a borrow, not `self`
    /// by value), since the caller still needs the handle afterwards to
    /// call [`ApiHandle::wait_drained`], and it has to reach both listeners.
    /// The value stays `true` once sent, so a serving task that starts
    /// waiting only after this call still sees it.
    ///
    /// Existing connections (in-flight requests, open SSE streams) are left
    /// running; [`ApiHandle::wait_drained`] is what waits for those. Calling
    /// this *before* any other shutdown-time work — rather than only at the
    /// end, as the pre-U8 single [`ApiHandle::shutdown`] call did — is what
    /// closes the window where a fresh mutating request (`POST /tasks`,
    /// `/input`) could still land after the daemon has already decided it is
    /// shutting down.
    pub fn stop_accepting(&self) {
        self.shutdown.send_replace(true);
    }

    /// Waits for every serving task to actually end — every connection has
    /// either finished on its own or [`ApiHandle::stop_accepting`] already
    /// asked it to stop accepting new ones.
    pub async fn wait_drained(self) {
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Starts the local API server on a random loopback port.
///
/// `catalog_dir` is the daemon's own catalogue: `POST /tasks` resolves a
/// workflow reference in it.
///
/// The returned [`ApiHandle`] carries the bound address and the token every
/// request must present as `Authorization: Bearer <token>`.
pub async fn start(catalog_dir: PathBuf) -> Result<ApiHandle, ApiStartError> {
    start_with_harness_selector(catalog_dir, None).await
}

/// Starts the API server with the daemon's shared default-harness selector.
///
/// The compatibility [`start`] entry point remains useful to older embedded
/// API tests that do not compose an agent selector. Daemons must call this
/// function so the settings resource and executor observe the same `Arc`.
pub async fn start_with_harness_selector(
    catalog_dir: PathBuf,
    harness_selector: Option<Arc<DefaultHarnessSelector>>,
) -> Result<ApiHandle, ApiStartError> {
    start_with_services(
        catalog_dir,
        ApiServices {
            harness_selector,
            control: None,
            local_launch: None,
            catalogue: None,
            catalog_sets: None,
            workflows: None,
            connection_name: None,
            branch_lister: None,
            internal_routes: None,
            oidc_client: None,
            local_controller_listener: false,
        },
    )
    .await
}

/// What the daemon shares with its API server.
#[derive(Clone, Default)]
pub struct ApiServices {
    /// The live default-harness selector (D54).
    pub harness_selector: Option<Arc<DefaultHarnessSelector>>,
    /// The remote-task control plane (U2): its owner, controller and runner
    /// routes are served only when there is one.
    pub control: Option<Arc<ProtocolService>>,
    /// Resolver shared with the local create facade. It accepts daemon-local
    /// workflow references before sealing them into a control-plane task.
    pub local_launch: Option<Arc<CatalogLaunchResolver>>,
    /// The approved catalogue versions: the active one is what the routes
    /// read, and the approval routes change it. The daemon shares the store
    /// of its launch resolver. Without it the routes read the catalogue
    /// directory with [`Self::workflows`], and the approval routes answer
    /// `503`.
    pub catalogue: Option<Arc<CatalogueStore>>,
    /// The shared catalog sets the owner lists and asks to update; the
    /// routes answer `503` without them. A test names its own, with a fake
    /// fetcher.
    pub catalog_sets: Option<Arc<CatalogSets>>,
    /// The workflows the owner API lists (U6). Defaults to the resolver of
    /// the catalogue directory and the server user's own directory; a test
    /// names its own so it never reads the developer's `~/.config`.
    pub workflows: Option<WorkflowResolver>,
    /// What a client shows as the name of this connection (U6); `local` for
    /// a trusted daemon and `remote` for a network-mode server by default.
    pub connection_name: Option<String>,
    /// How the branches of a repository's remote are listed. Defaults to
    /// `git ls-remote`; a test names its own so it never runs git.
    pub branch_lister: Option<Arc<dyn BranchLister>>,
    /// Extra routes of the internal listener only (the status routes
    /// behind the gateway secret); never served on the public listener,
    /// and not at all without an internal listener.
    pub internal_routes: Option<axum::Router>,
    /// The login configuration published on `GET /auth/v1/client-config`
    /// (public listener, no token); `None` answers `404`.
    pub oidc_client: Option<OidcClientConfig>,
    /// Whether to open a `127.0.0.1` listener with only the controller and
    /// runner routes, for the local controller a network server starts.
    pub local_controller_listener: bool,
}

impl fmt::Debug for ApiServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiServices")
            .field("harness_selector", &self.harness_selector)
            .field("control", &self.control.is_some())
            .field("local_launch", &self.local_launch.is_some())
            .field("catalogue", &self.catalogue.is_some())
            .field("catalog_sets", &self.catalog_sets.is_some())
            .field("workflows", &self.workflows)
            .field("connection_name", &self.connection_name)
            .field("branch_lister", &self.branch_lister.is_some())
            .field("internal_routes", &self.internal_routes.is_some())
            .field("oidc_client", &self.oidc_client)
            .field("local_controller_listener", &self.local_controller_listener)
            .finish()
    }
}

/// Starts the API server with everything the daemon shares with it, in
/// trusted mode on a random loopback port.
pub async fn start_with_services(
    catalog_dir: PathBuf,
    services: ApiServices,
) -> Result<ApiHandle, ApiStartError> {
    serve(catalog_dir, services, ServerSecurity::trusted_loopback()).await
}

/// How the server is exposed and who may call it.
#[derive(Debug, Clone)]
pub enum ServerSecurity {
    /// Loopback only, the process's random token.
    Trusted {
        /// A loopback address; anything else is refused.
        bind: SocketAddr,
        /// Browser origins allowed to call.
        cors: CorsPolicy,
    },
    /// OIDC users behind a TLS-terminating proxy.
    Network {
        /// Where to listen.
        bind: SocketAddr,
        /// Where the internal listener listens, when there is one: the
        /// controller, runner and observer routes and `/internal/v1`, with
        /// no trusted-proxy check.
        internal_bind: Option<SocketAddr>,
        /// Token verification and the installation owner.
        auth: Arc<NetworkAuth>,
        /// The proxies allowed to connect.
        proxy: ProxyPolicy,
        /// Browser origins allowed to call.
        cors: CorsPolicy,
    },
}

impl ServerSecurity {
    /// Trusted mode on a system-chosen loopback port.
    pub fn trusted_loopback() -> Self {
        Self::Trusted {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            cors: CorsPolicy::deny(),
        }
    }
}

/// Starts the API server in the given security mode.
pub async fn serve(
    catalog_dir: PathBuf,
    services: ApiServices,
    security: ServerSecurity,
) -> Result<ApiHandle, ApiStartError> {
    let (bind, internal_bind, auth, proxy, cors) = match security {
        ServerSecurity::Trusted { bind, cors } => {
            let ip = bind.ip();
            let mapped = matches!(ip, std::net::IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some());
            if !ip.is_loopback() || mapped {
                return Err(ApiStartError::refused(format!(
                    "trusted mode serves only on loopback, not on {bind}"
                )));
            }
            let token = Uuid::new_v4().to_string();
            (bind, None, OwnerAuth::Trusted { token }, None, cors)
        }
        ServerSecurity::Network {
            bind,
            internal_bind,
            auth,
            proxy,
            cors,
        } => (
            bind,
            internal_bind,
            OwnerAuth::Network(auth),
            Some(proxy),
            cors,
        ),
    };
    let token = match &auth {
        OwnerAuth::Trusted { token } => token.clone(),
        OwnerAuth::Network(_) => String::new(),
    };
    let listener = TcpListener::bind(bind).await.map_err(ApiStartError)?;
    let addr = listener.local_addr().map_err(ApiStartError)?;
    let internal = match internal_bind {
        Some(internal_bind) => {
            let listener = TcpListener::bind(internal_bind)
                .await
                .map_err(ApiStartError)?;
            let addr = listener.local_addr().map_err(ApiStartError)?;
            Some((listener, addr))
        }
        None => None,
    };
    let internal_addr = internal.as_ref().map(|(_, addr)| *addr);
    let local_controller = if services.local_controller_listener {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .map_err(ApiStartError)?;
        let addr = listener.local_addr().map_err(ApiStartError)?;
        Some((listener, addr))
    } else {
        None
    };
    let local_controller_addr = local_controller.as_ref().map(|(_, addr)| *addr);

    // With an internal listener, the observer routes move there; without
    // one, the one listener serves everything (behind the proxy check).
    let control = services.control.clone();
    let internal_routes = services.internal_routes.clone();
    let mut app = if internal.is_some() {
        routes::public_router(auth, catalog_dir, services)
    } else {
        routes::router(auth, catalog_dir, services)
    };
    if let Some(cors) = gate::cors_layer(&cors) {
        app = app.layer(cors);
    }
    // Outermost: in network mode nothing — not even a CORS preflight — is
    // answered to a peer that is not a trusted proxy.
    if let Some(proxy) = proxy {
        app = app.layer(axum::middleware::from_fn_with_state(
            Arc::new(proxy),
            gate::require_trusted_proxy,
        ));
    }
    let (shutdown, _) = watch::channel(false);
    let mut tasks = vec![spawn_serving(listener, app, shutdown.subscribe())];
    // The internal app has no proxy check and no CORS layer: no browser
    // and no proxy is meant to reach it (D91).
    if let Some((listener, _)) = internal {
        let mut app = routes::internal_router(control.clone());
        if let Some(extra) = internal_routes {
            app = app.merge(extra);
        }
        tasks.push(spawn_serving(listener, app, shutdown.subscribe()));
    }
    // Loopback only, so no proxy check and no CORS layer either.
    if let Some((listener, _)) = local_controller {
        let app = routes::local_controller_router(control);
        tasks.push(spawn_serving(listener, app, shutdown.subscribe()));
    }

    Ok(ApiHandle {
        addr,
        internal_addr,
        local_controller_addr,
        token,
        tasks,
        shutdown,
    })
}

/// Serves `app` on `listener` until `shutdown` turns `true`.
fn spawn_serving(
    listener: TcpListener,
    app: axum::Router,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            // A dropped handle leaves the server running (see `ApiHandle`).
            if shutdown.wait_for(|stop| *stop).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
        .await;
    })
}
