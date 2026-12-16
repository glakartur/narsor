//! `narsor-gateway`: see the library documentation.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser as _;
use narsor_gateway::fleet::Fleet;
use narsor_gateway::instance_api::HttpInstanceApi;
use narsor_gateway::kube::HttpKube;
use narsor_gateway::proxy::{router, GatewayState};
use narsor_gateway::settings::{Args, GatewaySettings};
use narsor_gateway::supervisor::Supervisor;
use narsor_shared::kube_access::ClusterAccess;

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let settings = match GatewaySettings::from_args(args) {
        Ok(settings) => settings,
        Err(problems) => {
            for problem in problems {
                eprintln!("narsor-gateway: {problem}");
            }
            return ExitCode::from(2);
        }
    };
    match run(settings).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("narsor-gateway: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(settings: GatewaySettings) -> Result<(), String> {
    let access = ClusterAccess::in_cluster(settings.namespace.clone())?;
    let kube = HttpKube::new(&access, settings.instances_configmap.clone())?;
    let api = HttpInstanceApi::new(&settings.upstream_template, settings.internal_port)?;
    let supervisor = Supervisor::new(
        Fleet::default(),
        Arc::new(kube),
        Arc::new(api),
        settings.timing,
        settings.sleep,
    );
    // The first pass before serving: requests find the instances at once.
    supervisor.tick(chrono::Utc::now()).await;
    tokio::spawn(supervisor.clone().run(settings.poll_interval));
    let bind = settings.bind;
    let state = Arc::new(GatewayState::new(settings, supervisor)?);
    state.check_login().await;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|error| format!("cannot listen on {bind}: {error}"))?;
    tracing::info!(%bind, namespace = %access.namespace, "gateway: serving");
    axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await
    .map_err(|error| format!("the listener failed: {error}"))
}

/// SIGTERM (the kubelet) or Ctrl-C.
async fn shutdown() {
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = terminate => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    tracing::info!("gateway: stopping");
}
