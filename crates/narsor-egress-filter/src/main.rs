use std::io::IsTerminal;

use clap::{Parser, Subcommand};
use tracing_subscriber::{EnvFilter, FmtSubscriber};

/// The egress filter of a Kubernetes task Pod.
#[derive(Parser)]
#[command(name = "narsor-egress-filter", version = narsor_protocol::VERSION)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set the nftables rules that send the task's TCP and DNS to the
    /// filter and drop the rest of its egress, then exit (egress-init).
    Init,
    /// Judge the task's redirected TCP connections and DNS queries against
    /// the allowlist and report blocked attempts (egress-filter sidecar).
    Run,
    /// Exit 0 when the sidecar's listeners are bound, else 1 (the
    /// sidecar's startup probe).
    Ready,
}

fn main() {
    let code = match Args::parse().command {
        Command::Init => narsor_egress_filter::init::run(),
        Command::Run => {
            init_tracing();
            narsor_egress_filter::sidecar::run()
        }
        Command::Ready => narsor_egress_filter::sidecar::ready(),
    };
    std::process::exit(code);
}

/// Logs to stderr at the level `RUST_LOG` names, `info` without it.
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
