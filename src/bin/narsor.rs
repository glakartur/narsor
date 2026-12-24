use std::path::PathBuf;
use std::sync::Mutex;

use clap::Parser;
use narsor::cli::{self, EXIT_FAILURE, EXIT_USAGE};
use narsor::config::{self, Flags};
use narsor::tui::paths::TuiStatePaths;
use tracing_subscriber::{EnvFilter, FmtSubscriber};

#[derive(Debug, Parser)]
#[command(
    name = "narsor",
    version = narsor_protocol::VERSION,
    about = "Narsor terminal interface"
)]
struct Args {
    /// Narsor data directory (executions and workspaces).
    #[arg(long, global = true, value_name = "DIRECTORY")]
    root: Option<PathBuf>,

    /// Configuration file to read instead of searching for one.
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// The control plane to talk to [env: NARSOR_SERVER]; without both,
    /// `client.server`, else the local daemon.
    #[arg(long, global = true, value_name = "URL")]
    server: Option<String>,

    /// File holding the OIDC access token for `--server`.
    #[arg(long, global = true, env = "NARSOR_TOKEN_FILE", value_name = "FILE")]
    token_file: Option<PathBuf>,

    /// Command printing the OIDC access token for `--server`.
    #[arg(
        long,
        global = true,
        env = "NARSOR_TOKEN_COMMAND",
        value_name = "COMMAND"
    )]
    token_command: Option<String>,

    /// Kept for compatibility; the interface always uses the configured backend.
    #[arg(long)]
    remote: bool,

    /// Checks the configuration, prints the report as JSON and exits 0 (no
    /// problem) or 1, without starting anything (`narsor-cli config show`).
    #[arg(long, hide = true)]
    check_config: bool,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    if let Some(warning) = cli::tui_remote_warning(args.remote) {
        eprintln!("{warning}");
    }
    let flags = Flags {
        root: args.root,
        config: args.config,
    };
    let environment = config::resolve::environment_from_process();
    let resolved = config::resolve(&flags, &environment, config::Scope::TUI);
    if args.check_config {
        let problems = config::Problem::of_resolution(&resolved);
        config::CheckReport::build("narsor", &resolved, &problems).print_and_exit();
    }
    // R26: an un-migrated configuration runs on built-in values; say so.
    if let Some(warning) = config::legacy::warning(&resolved, &environment) {
        eprintln!("narsor: warning: {warning}");
    }

    if !resolved.is_ok() {
        for error in resolved.errors() {
            eprintln!("{error}");
        }
        std::process::exit(if resolved.has_usage_error() {
            EXIT_USAGE
        } else {
            EXIT_FAILURE
        });
    }
    if let Some(directive) = resolved.log_directive() {
        // The terminal interface's own log, never the server's (KTD6).
        if let Ok(file) = TuiStatePaths::new(resolved.state_dir()).open_log() {
            let subscriber = FmtSubscriber::builder()
                .with_env_filter(EnvFilter::builder().parse_lossy(directive))
                .with_writer(Mutex::new(file))
                .with_ansi(false)
                .with_target(false)
                .finish();
            if tracing::subscriber::set_global_default(subscriber).is_err() {
                eprintln!("could not initialize tracing subscriber");
                std::process::exit(EXIT_FAILURE);
            }
        }
    }
    let target = cli::remote::server_target(
        cli::remote::ServerSources {
            flag: args.server,
            env: std::env::var(cli::remote::SERVER_ENV).ok(),
            config: resolved
                .text(config::SettingKey::ClientServer)
                .map(str::to_string),
        },
        args.token_file,
        args.token_command,
    );
    if let Err(error) = cli::commands::tui(&resolved, &flags, &target) {
        // A signal ends the interface without a message.
        if !error.message.is_empty() {
            eprintln!("{}", error.message);
        }
        std::process::exit(error.exit_code);
    }
}
