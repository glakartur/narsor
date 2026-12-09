//! `narsor-admin`: add, list and remove Narsor instances on a Kubernetes
//! cluster, and upgrade the fleet.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use narsor_admin::Result;

#[derive(Parser)]
#[command(name = "narsor-admin", version = narsor_protocol::VERSION, about = "Manage the Narsor instances of a Kubernetes cluster")]
struct Cli {
    /// The admin configuration (default: $NARSOR_ADMIN_CONFIG, else
    /// ~/.config/narsor/admin.yaml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add, list, remove instances, or show a claim code.
    #[command(subcommand)]
    Instance(InstanceCommand),
    /// Upgrade instances to a release: servers before controllers,
    /// sleeping instances without waking them.
    Upgrade(UpgradeArgs),
}

#[derive(Subcommand)]
enum InstanceCommand {
    /// Install a user's instance and print its URL and claim code.
    Add {
        /// The user name (namespace narsor-u-<user>).
        user: String,
        /// Who may administer the namespace: User:<name>, Group:<name> or
        /// ServiceAccount:<namespace>/<name>; repeatable.
        #[arg(long = "subject", required = true)]
        subjects: Vec<String>,
        /// An images.json file or a release tag (default: images in the
        /// configuration).
        #[arg(long)]
        images: Option<String>,
    },
    /// List the instances.
    List,
    /// Remove a user's instance and all its data.
    Remove {
        /// The user name.
        user: String,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Show an unclaimed instance's claim code.
    ClaimCode {
        /// The user name.
        user: String,
    },
}

#[derive(Args)]
struct UpgradeArgs {
    /// Every instance in the registry.
    #[arg(long)]
    all: bool,
    /// The users whose instances to upgrade.
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    users: Vec<String>,
    /// An images.json file or a release tag.
    #[arg(long, required = true)]
    images: String,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("narsor-admin: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let _ = (cli.config, cli.command);
    Ok(())
}
