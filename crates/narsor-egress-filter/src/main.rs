use clap::{Parser, Subcommand};

/// The egress filter of a Kubernetes task Pod.
#[derive(Parser)]
#[command(name = "narsor-egress-filter", version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set the nftables rules that send the task's TCP and DNS to the
    /// filter and drop the rest of its egress, then exit (egress-init).
    Init,
}

fn main() {
    let code = match Args::parse().command {
        Command::Init => narsor_egress_filter::init::run(),
    };
    std::process::exit(code);
}
