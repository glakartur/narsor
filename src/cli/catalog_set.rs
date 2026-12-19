//! `narsor-cli catalog-set …`: the owner's shared catalog sets.
//!
//! | command | what |
//! | --- | --- |
//! | `catalog-set list [--json]` | the registered sets with their copy, updates and problems, and the problems of `catalog-sets.yaml` |
//! | `catalog-set update [<PREFIX>] [--no-wait]` | asks for an update of one set or of all sets, and waits until it ends |
//!
//! The server does not wait for an update (KTD10): `update` asks for it,
//! then reads the list every [`POLL_INTERVAL`] until no requested set is
//! requested or updating, for at most [`WAIT_LIMIT`]. It fails when a
//! requested set has a problem from an attempt that ended after the
//! request. The commands go through [`CatalogSetApi`] and a [`PollClock`],
//! and print through the pure functions of [`super::catalog_set_text`]:
//! all three are what the tests drive.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use clap::Subcommand;
use futures::future::BoxFuture;

use super::catalog_set_text::{
    catalog_set_list_output, catalog_set_update_output, failed_sets, update_pending,
};
use super::commands::{CliError, Result};
use super::remote::failure;
use super::task_text::safe_json;
use crate::api::{ApiClient, ClientError, ServerTarget};
use crate::config::Flags;
use crate::controller_protocol::CatalogSetListResponse;
use crate::domain::without_unsafe_chars;

/// How often `update` reads the list while it waits.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How long `update` waits for the update to end.
pub const WAIT_LIMIT: Duration = Duration::from_secs(10 * 60);

/// What `narsor-cli catalog-set` can be asked to do.
#[derive(Debug, Subcommand)]
pub enum CatalogSetCommand {
    /// Lists the registered catalog sets with their commit, last update and
    /// problems, and the problems of catalog-sets.yaml.
    List {
        /// Print the server's answer as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Asks the server to update one catalog set, or all of them, and waits
    /// until the update ends (at most 10 minutes).
    Update {
        /// The prefix of the set; without it, every registered set.
        #[arg(value_name = "PREFIX")]
        prefix: Option<String>,
        /// Return at once; do not wait for the update.
        #[arg(long)]
        no_wait: bool,
    },
}

/// What a command prints, and the failure it ends with, if any: `update`
/// prints the result also when a set failed.
#[derive(Debug)]
pub struct Outcome {
    pub output: String,
    pub failure: Option<String>,
}

impl Outcome {
    fn done(output: String) -> Self {
        Self {
            output,
            failure: None,
        }
    }
}

/// Runs one `narsor-cli catalog-set` command.
pub async fn catalog_set(
    command: CatalogSetCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let client = crate::api::connect(target, state, flags)
        .await
        .map(crate::cli::remote::with_wake_notice)
        .map_err(CliError::failure)?;
    let outcome = operate(&client, command, &SystemClock).await?;
    print!("{}", outcome.output);
    match outcome.failure {
        Some(message) => Err(CliError::failure(message)),
        None => Ok(()),
    }
}

/// The owner's catalog set routes, as the commands use them: the API
/// client in `narsor-cli`, a double in tests.
pub trait CatalogSetApi: Send + Sync {
    /// The registered sets and the problems of the registration file.
    fn catalog_sets(
        &self,
    ) -> BoxFuture<'_, std::result::Result<CatalogSetListResponse, ClientError>>;

    /// Asks for an update of the set `prefix`, or of every set.
    fn update_catalog_sets<'a>(
        &'a self,
        prefix: Option<&'a str>,
    ) -> BoxFuture<'a, std::result::Result<CatalogSetListResponse, ClientError>>;
}

impl CatalogSetApi for ApiClient {
    fn catalog_sets(
        &self,
    ) -> BoxFuture<'_, std::result::Result<CatalogSetListResponse, ClientError>> {
        Box::pin(ApiClient::catalog_sets(self))
    }

    fn update_catalog_sets<'a>(
        &'a self,
        prefix: Option<&'a str>,
    ) -> BoxFuture<'a, std::result::Result<CatalogSetListResponse, ClientError>> {
        Box::pin(ApiClient::update_catalog_sets(self, prefix))
    }
}

/// The time `update` measures and waits with: the system clock in
/// `narsor-cli`, a clock that moves on each pause in tests.
pub trait PollClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    fn pause(&self, duration: Duration) -> BoxFuture<'_, ()>;
}

/// The wall clock and tokio's sleep.
pub struct SystemClock;

impl PollClock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn pause(&self, duration: Duration) -> BoxFuture<'_, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// Runs one catalog set command on `api` and returns what it prints.
pub async fn operate<A, C>(api: &A, command: CatalogSetCommand, clock: &C) -> Result<Outcome>
where
    A: CatalogSetApi + ?Sized,
    C: PollClock + ?Sized,
{
    match command {
        CatalogSetCommand::List { json } => {
            let listing = api
                .catalog_sets()
                .await
                .map_err(|error| failure("Could not list the catalog sets", error))?;
            if json {
                return json_output(&listing).map(Outcome::done);
            }
            Ok(Outcome::done(catalog_set_list_output(
                &listing,
                clock.now(),
            )))
        }
        CatalogSetCommand::Update { prefix, no_wait } => {
            update(api, prefix.as_deref(), no_wait, clock).await
        }
    }
}

/// `update`: ask, then wait until no requested set is requested or
/// updating.
async fn update<A, C>(api: &A, prefix: Option<&str>, no_wait: bool, clock: &C) -> Result<Outcome>
where
    A: CatalogSetApi + ?Sized,
    C: PollClock + ?Sized,
{
    let since = clock.now();
    let mut listing = api
        .update_catalog_sets(prefix)
        .await
        .map_err(|error| update_failure(prefix, error))?;
    let requested: Vec<String> = match prefix {
        Some(prefix) => vec![prefix.to_string()],
        None => listing.sets.iter().map(|set| set.prefix.clone()).collect(),
    };
    if no_wait {
        let mut output = catalog_set_update_output(&listing, &requested, since, clock.now());
        output.push_str("Follow the update with `narsor-cli catalog-set list`.\n");
        return Ok(Outcome::done(output));
    }
    let deadline = since + chrono::Duration::from_std(WAIT_LIMIT).expect("a short limit");
    while update_pending(&listing, &requested) {
        if clock.now() >= deadline {
            let output = catalog_set_update_output(&listing, &requested, since, clock.now());
            return Ok(Outcome {
                output,
                failure: Some(
                    "The update has not ended after 10 minutes; follow it with \
                     `narsor-cli catalog-set list`."
                        .to_string(),
                ),
            });
        }
        clock.pause(POLL_INTERVAL).await;
        listing = api
            .catalog_sets()
            .await
            .map_err(|error| failure("Could not read the catalog sets", error))?;
    }
    let output = catalog_set_update_output(&listing, &requested, since, clock.now());
    let failed: Vec<String> = failed_sets(&listing, &requested, since)
        .into_iter()
        .map(|set| format!("'{}'", without_unsafe_chars(&set.prefix)))
        .collect();
    let failure = (!failed.is_empty())
        .then(|| format!("The update of catalog set {} failed.", failed.join(", ")));
    Ok(Outcome { output, failure })
}

/// The refusal of an update request; an unknown prefix is named.
fn update_failure(prefix: Option<&str>, error: ClientError) -> CliError {
    match (prefix, error) {
        (Some(prefix), ClientError::NotFound) => CliError::failure(format!(
            "No catalog set is registered with the prefix '{}'.",
            without_unsafe_chars(prefix)
        )),
        (Some(prefix), error) => failure(
            &format!(
                "Could not update catalog set '{}'",
                without_unsafe_chars(prefix)
            ),
            error,
        ),
        (None, error) => failure("Could not update the catalog sets", error),
    }
}

/// `value` as pretty JSON, cleaned like `task show --json`, with a final
/// newline.
fn json_output<T: serde::Serialize>(value: &T) -> Result<String> {
    safe_json(value)
        .map(|json| format!("{json}\n"))
        .map_err(|error| CliError::failure(format!("Could not write JSON: {error}")))
}
