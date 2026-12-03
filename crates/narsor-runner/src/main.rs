use clap::Parser;
use narsor_runner::runner::cli::{run_command, RunnerArgs};

#[derive(Debug, Parser)]
#[command(
    name = "narsor-runner",
    version = narsor_protocol::VERSION,
    about = "Run one task workload"
)]
struct Args {
    #[command(flatten)]
    runner: RunnerArgs,
}

#[tokio::main]
async fn main() {
    // The MCP helper of the conductor: a subcommand with its own contract
    // (no task arguments), so it is picked before the runner's arguments.
    if std::env::args().nth(1).as_deref()
        == Some(narsor_protocol::conductor_ops::CONDUCTOR_TOOLS_SUBCOMMAND)
    {
        std::process::exit(narsor_runner::conductor_tools::run().await);
    }
    let exit = run_command(Args::parse().runner).await;
    std::process::exit(exit);
}
