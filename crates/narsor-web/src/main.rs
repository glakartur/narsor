//! `narsor-web`: the HTTP server of the browser interface.
//!
//! It serves the files of the interface and passes the owner API on to a
//! `narsor-server`: the local daemon (`web.upstream: local`, discovered or
//! launched like the CLI and the TUI do) or a server at a URL. The settings
//! and their rules are in [`narsor_web::settings`], the proxy and its guards
//! in [`narsor_web::gateway`], the approval of the catalogue in
//! [`narsor_web::catalog`].

use std::future::IntoFuture as _;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use narsor_api_client::api::login;
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::{ensure_daemon_running, ApiClient, DiscoveryError};
use narsor_catalog_client::{CatalogueClient, ClientOptions, StopSignals};
use narsor_shared::config::{self, CheckReport, Flags};
use narsor_web::catalog::CatalogueService;
use narsor_web::gateway::{Gateway, Reconnect, Upstream};
use narsor_web::launch;
use narsor_web::paths::WebStatePaths;
use narsor_web::settings::{configure, TokenMode, Upstream as UpstreamSetting, WebSettings};
use tokio::net::TcpListener;

/// The browser interface of Narsor.
#[derive(Debug, Parser)]
#[command(name = "narsor-web", version = narsor_protocol::VERSION)]
struct Cli {
    /// One directory for the catalogue, the state and the work.
    #[arg(long, global = true, value_name = "DIR")]
    root: Option<PathBuf>,
    /// The configuration file.
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Opens the interface in the browser, already signed in.
    #[arg(long)]
    open: bool,
    /// A file whose content is the server's token (for a URL upstream).
    #[arg(long, env = "NARSOR_TOKEN_FILE", value_name = "FILE")]
    token_file: Option<PathBuf>,
    /// A command that prints the server's token (for a URL upstream).
    #[arg(long, env = "NARSOR_TOKEN_COMMAND", value_name = "COMMAND")]
    token_command: Option<String>,
    /// Checks the configuration, prints the report as JSON and exits 0 (no
    /// problem) or 1, without starting anything (`narsor-cli config show`).
    #[arg(long, hide = true)]
    check_config: bool,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    if let Err(message) = run(cli).await {
        eprintln!("narsor-web: {message}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let flags = Flags {
        root: cli.root.clone(),
        config: cli.config.clone(),
    };
    let environment = config::resolve::environment_from_process();
    let resolved = config::resolve(&flags, &environment, config::Scope::WEB);
    if cli.check_config {
        let problems = configure(&resolved).err().unwrap_or_default();
        CheckReport::build("narsor-web", &resolved, &problems).print_and_exit();
    }
    // R26: an un-migrated configuration runs on built-in values; say so.
    if let Some(warning) = config::legacy::warning(&resolved, &environment) {
        tracing::warn!("{warning}");
    }
    let settings = configure(&resolved).map_err(|problems| {
        let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
        format!(
            "the configuration does not hold up:\n  {}",
            problems.join("\n  ")
        )
    })?;
    // The state root: the daemon is found in its rendezvous directory
    // (`run/`), and this binary's own files are in its own directory there.
    let state = resolved.state_dir().to_path_buf();
    let paths = WebStatePaths::new(&state);

    let upstream = Arc::new(upstream(&settings, &cli, &state, &flags).await?);
    let listener = TcpListener::bind(settings.bind)
        .await
        .map_err(|error| format!("could not listen on {}: {error}", settings.bind))?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;

    let session = match settings.token {
        TokenMode::Server => Some(new_session(&paths)?),
        TokenMode::Passthrough => None,
    };
    let page = format!("http://{address}/ui/");
    println!(
        "narsor-web: {page} → {} (token: {})",
        describe(&settings),
        settings.token.word()
    );
    if session.is_some() {
        println!(
            "narsor-web: the session token is in {} (or start with --open)",
            paths.session_file().display()
        );
    }
    if cli.open {
        let url = match &session {
            Some(session) => format!("{page}#token={session}"),
            None => page.clone(),
        };
        match launch::write_launch_page(&paths, &url).and_then(|file| launch::start_browser(&file))
        {
            Ok(()) => println!("narsor-web: opened {page} in the browser"),
            Err(error) => eprintln!(
                "narsor-web: could not open a browser with {} ({error})",
                launch::OPENER
            ),
        }
    }

    let mut gateway = Gateway::new(
        Arc::clone(&upstream),
        settings.token,
        session,
        address.port(),
    );
    // From here on a signal does not end the process by itself: `serve` does.
    let signals = StopSignals::listen().map_err(|error| error.to_string())?;
    // Git and scripts of the owner run only on the owner's own computer.
    let catalogue = (settings.token == TokenMode::Server).then(|| {
        let server_url = match &settings.upstream {
            UpstreamSetting::Local => None,
            UpstreamSetting::Url(url) => Some(url.as_str()),
        };
        CatalogueService::new(CatalogueClient::new(ClientOptions::of(
            &resolved, server_url, upstream,
        )))
    });
    if let Some(service) = &catalogue {
        gateway = gateway.with_catalogue(service.clone());
        let interval = resolved.image_check_interval().map(Duration::from_secs);
        if let Some(interval) = interval.filter(|_| settings.image_check) {
            service.spawn_checks(interval);
        }
    }
    serve(listener, gateway.router(), signals, catalogue).await
}

/// How long the requests that run may take to end after a signal. An open
/// event stream has no end of its own.
const END_GRACE: Duration = Duration::from_secs(1);

/// Serves until a signal, and then stops what the approval started: its
/// builds and scripts lead process groups of their own, which would go on.
async fn serve(
    listener: TcpListener,
    app: axum::Router,
    mut signals: StopSignals,
    catalogue: Option<CatalogueService>,
) -> Result<(), String> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = stopped.await;
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        ended = &mut server => return ended.map_err(|error| error.to_string()),
        _ = signals.next() => {}
    }
    drop(stop);
    let stop_catalogue = async {
        if let Some(service) = &catalogue {
            service.shutdown().await;
        }
    };
    let _ = tokio::join!(tokio::time::timeout(END_GRACE, server), stop_catalogue);
    Ok(())
}

fn describe(settings: &WebSettings) -> String {
    match &settings.upstream {
        UpstreamSetting::Local => "the local daemon".to_string(),
        UpstreamSetting::Url(url) if settings.upstream_from_client_server => {
            format!("{url} (client.server)")
        }
        UpstreamSetting::Url(url) => url.clone(),
    }
}

/// The client of the server the API goes to.
async fn upstream(
    settings: &WebSettings,
    cli: &Cli,
    state: &Path,
    flags: &Flags,
) -> Result<Upstream, String> {
    match &settings.upstream {
        UpstreamSetting::Local => {
            let client = local_daemon(state.to_path_buf(), flags.clone()).await?;
            let state = state.to_path_buf();
            let flags = flags.clone();
            let reconnect: Reconnect = Arc::new(move || {
                let state = state.clone();
                let flags = flags.clone();
                Box::pin(local_daemon(state, flags))
            });
            Ok(Upstream::reconnecting(client, reconnect))
        }
        UpstreamSetting::Url(url) => {
            let source = match settings.token {
                // The server's own token: an explicit source, else the
                // login store of `narsor-cli auth login`.
                TokenMode::Server => {
                    let login_dir = login::default_login_dir();
                    login::choose_token_source(token_source(cli), login_dir.as_deref(), url)
                        .ok_or_else(|| {
                            format!(
                                "no token for {url}: run `narsor-cli auth login`, or set \
                                 NARSOR_TOKEN, NARSOR_TOKEN_FILE (--token-file) or \
                                 NARSOR_TOKEN_COMMAND (--token-command), or set web.token: \
                                 passthrough so the browser presents its own token"
                            )
                        })?
                }
                // In the passthrough mode the browser's token is sent; the
                // client's own token is never used.
                TokenMode::Passthrough => {
                    token_source(cli).unwrap_or_else(|| TokenSource::Static(String::new()))
                }
            };
            let client = ApiClient::remote(url, source).map_err(|error| error.to_string())?;
            Ok(Upstream::fixed(client))
        }
    }
}

/// The local daemon of `state`, launched when none runs.
async fn local_daemon(state: PathBuf, flags: Flags) -> Result<ApiClient, String> {
    ensure_daemon_running(&state, &flags)
        .await
        .map_err(|error| match error {
            DiscoveryError::NetworkMode => format!(
                "{error}: set web.upstream to the server's URL and give narsor-web a token, or \
                 set web.token: passthrough"
            ),
            other => format!("could not reach the narsor daemon: {other}"),
        })
}

/// The server's token as the operator gave it.
fn token_source(cli: &Cli) -> Option<TokenSource> {
    if let Some(file) = &cli.token_file {
        return Some(TokenSource::File(file.clone()));
    }
    if let Some(command) = &cli.token_command {
        return Some(TokenSource::Command(command.clone()));
    }
    std::env::var("NARSOR_TOKEN")
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .map(TokenSource::Static)
}

/// A new session token, also written for the operator only.
fn new_session(paths: &WebStatePaths) -> Result<String, String> {
    let session = uuid::Uuid::new_v4().simple().to_string();
    paths
        .create()
        .map_err(|error| format!("could not create {}: {error}", paths.dir().display()))?;
    let path = paths.session_file();
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.to_string()),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    writeln!(file, "{session}").map_err(|error| error.to_string())?;
    Ok(session)
}
