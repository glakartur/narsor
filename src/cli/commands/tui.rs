//! `tui`: the full-screen interface.

use narsor_catalog_client::{CatalogueClient, ClientOptions};

use crate::config::{Flags, Resolved};

use super::{CliError, Result};

/// `narsor tui` — the full-screen interface over the control plane `target`
/// names: a remote server, or the local daemon of the state directory
/// (launched when none runs, as for every other command). For a remote
/// server it first runs the claim step of `auth login`: a person who does
/// not own the instance gets the reason, and the interface does not open.
///
/// The loop is async but this entry point is not, because the subcommand
/// dispatch calls it from inside the runtime `main` already started. So the
/// current worker thread is handed over with `block_in_place` and the loop is
/// driven on it: spawning a second runtime inside the first would panic, and
/// the interface has to own a thread anyway — it blocks on keys.
pub fn tui(config: &Resolved, flags: &Flags, target: &crate::api::ServerTarget) -> Result<()> {
    let state = config.state_dir();
    let handle = tokio::runtime::Handle::current();
    let refresh_interval = config
        .tui_refresh_interval()
        .map(std::time::Duration::from_secs);
    let connection_name = target.server.clone().unwrap_or_else(|| "local".to_string());
    let check_interval = config
        .image_check_interval()
        .map(std::time::Duration::from_secs);
    tokio::task::block_in_place(move || {
        handle.block_on(async {
            let (client, credential) = match crate::api::resolve_server(target) {
                // Without a login the interface opens all the same, and
                // offers the sign-in.
                Some(server) => crate::tui::task_app::sign_in::remote_client(
                    &server,
                    target.token.clone(),
                    crate::api::login::default_login_dir().as_deref(),
                )
                .map_err(CliError::failure)?,
                None => (
                    crate::api::connect(target, state, flags)
                        .await
                        .map_err(CliError::failure)?,
                    crate::tui::task_app::sign_in::CredentialSource::Daemon,
                ),
            };
            // A remote instance without an owner takes its claim code
            // before the full screen; a local daemon is trusted.
            if crate::api::resolve_server(target).is_some() {
                crate::cli::remote::claim_before_tui(&client).await?;
            }
            let catalogue = |api: &crate::api::ApiClient| {
                let server = std::sync::Arc::new(api.clone());
                CatalogueClient::new(ClientOptions::of(config, target.server.as_deref(), server))
            };
            let stopped = crate::tui::run(
                client,
                credential,
                connection_name,
                refresh_interval,
                catalogue,
                check_interval,
            )
            .await
            .map_err(|error| {
                CliError::failure(format!(
                    "The terminal interface stopped with an error: {error}"
                ))
            })?;
            match stopped {
                None => Ok(()),
                Some(signal) => Err(CliError {
                    message: String::new(),
                    exit_code: signal.exit_code(),
                }),
            }
        })
    })
}
