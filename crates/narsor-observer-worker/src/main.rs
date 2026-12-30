use clap::Parser;
use narsor_observer_worker::cli::{run, WorkerArgs};
use std::io::IsTerminal;
use tracing_subscriber::{EnvFilter, FmtSubscriber};

#[tokio::main]
async fn main() {
    let args = WorkerArgs::parse();
    init_tracing();
    std::process::exit(run(args).await);
}

/// Logs to stderr at the level `RUST_LOG` names (`narsor-server` sets it from
/// its own; the Kubernetes controller sets it from `automation_worker_log`).
/// Without `RUST_LOG` the worker logs at `info`.
fn init_tracing() {
    let filter = match std::env::var("RUST_LOG") {
        Ok(directive) => EnvFilter::builder().parse_lossy(directive),
        Err(_) => EnvFilter::new("info"),
    };
    let subscriber = FmtSubscriber::builder()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(false)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);
}
