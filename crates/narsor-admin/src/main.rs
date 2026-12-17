//! `narsor-admin`: add, list and remove Narsor instances on a Kubernetes
//! cluster, check them against the cluster contract, and upgrade the
//! fleet.

use std::path::PathBuf;
use std::process::ExitCode;

use std::io::IsTerminal;

use clap::{Args, Parser, Subcommand};
use narsor_admin::cluster::cli::CliCluster;
use narsor_admin::commands::upgrade::{self, Selection};
use narsor_admin::commands::{add, claim_code, doctor, list, remove};
use narsor_admin::config::AdminConfig;
use narsor_admin::images::{ImageSet, ImagesSource};
use narsor_admin::values::Subject;
use narsor_admin::{AdminError, Result};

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
    /// Check an installed instance: its backend configuration and the
    /// cluster contract's outcomes, with the outcomes accepted at install.
    Doctor {
        /// The user name.
        user: String,
    },
}

#[derive(Subcommand)]
enum InstanceCommand {
    /// Install a user's instance and print its URL, and its claim code when
    /// it has no owner value.
    Add {
        /// The user name (Helm release narsor-u-<user>).
        user: String,
        /// The instance namespace (default: narsor-u-<user>). With the
        /// site profile's namespace mode `existing`, the platform must
        /// have created it.
        #[arg(long)]
        namespace: Option<String>,
        /// Who may administer the namespace: User:<name>, Group:<name> or
        /// ServiceAccount:<namespace>/<name>; repeatable.
        #[arg(long = "subject", required = true)]
        subjects: Vec<String>,
        /// The value of the platform's configured owner claim (the owner
        /// section of the configuration; default claim sub), for example
        /// the user's e-mail or sub: a token with this value owns the
        /// instance, and no claim code is needed. Pinned at install.
        #[arg(long, value_name = "VALUE")]
        owner: Option<String>,
        /// An images.json file or a release tag (default: images in the
        /// configuration).
        #[arg(long)]
        images: Option<String>,
        /// Install into a Namespace (in namespace mode create), and keep
        /// Secrets, that narsor-admin did not create.
        #[arg(long)]
        adopt: bool,
        /// A hardening outcome of the cluster contract that is not
        /// delivered or unverified and that you accept (for example
        /// no-privileged-pods); recorded in the registry with that state;
        /// repeatable.
        #[arg(long = "accept", value_name = "OUTCOME")]
        accept: Vec<String>,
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
            // Errors quote kubectl, helm and the instance.
            let error = narsor_admin::output::sanitize(&error.to_string());
            eprintln!("narsor-admin: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let config = AdminConfig::load(cli.config.as_deref())?;
    let cluster = CliCluster::new(&config)?;
    let mut out = std::io::stdout();
    match cli.command {
        Command::Instance(InstanceCommand::Add {
            user,
            namespace,
            subjects,
            owner,
            images,
            adopt,
            accept,
        }) => {
            let subjects = subjects
                .iter()
                .map(|subject| Subject::parse(subject))
                .collect::<Result<Vec<_>>>()?;
            let images = load_images(&config, images.as_deref())?;
            let request = add::AddRequest {
                user: &user,
                namespace: namespace.as_deref(),
                subjects: &subjects,
                owner: owner.as_deref(),
                images: &images,
                adopt,
                accept: &accept,
            };
            add::run(&cluster, &config, &request, &mut out)
        }
        Command::Instance(InstanceCommand::List) => list::run(&cluster, &config, &mut out),
        Command::Instance(InstanceCommand::Remove { user, yes }) => {
            let stdin = std::io::stdin();
            let interactive = stdin.is_terminal();
            remove::run(
                &cluster,
                &user,
                yes,
                interactive,
                &mut stdin.lock(),
                &mut out,
            )
        }
        Command::Instance(InstanceCommand::ClaimCode { user }) => {
            claim_code::run(&cluster, &user, &mut out)
        }
        Command::Doctor { user } => doctor::run(&cluster, &config, &user, &mut out),
        Command::Upgrade(args) => {
            // Refused before anything changes: a wrong version or a tag
            // instead of a digest.
            let images = load_images(&config, Some(&args.images))?;
            let selection = if args.all {
                Selection::All
            } else {
                Selection::Users(args.users)
            };
            upgrade::run(&cluster, &config, selection, &images, &mut out).map(|_| ())
        }
    }
}

/// The image set of `--images`, else of the configuration's `images`.
fn load_images(config: &AdminConfig, arg: Option<&str>) -> Result<ImageSet> {
    let arg = arg.or(config.images.as_deref()).ok_or_else(|| {
        AdminError::Invalid(
            "no images: pass --images <images.json|tag> or set images in the configuration"
                .to_string(),
        )
    })?;
    ImageSet::load(&ImagesSource::parse(arg)?, &config.release_images_url)
}
