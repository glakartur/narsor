//! `narsor-cli egress …`: the owner's task egress filter.
//!
//! | command | what |
//! | --- | --- |
//! | `egress status [--json]` | on or off, required, the own entries and the entries of the catalog sets |
//! | `egress on [--json]`, `egress off [--json]` | turns the filter on or off for task Pods created from now on |
//! | `egress add ENTRY... [--json]` | adds own entries (`host`, `host:22,2222`, `10.0.0.0/8:5432`) |
//! | `egress remove ENTRY... [--json]` | removes own entries; a set entry changes only with a catalogue approval |
//! | `egress attempts [--task ID] [--json]` | the blocked attempts of the instance, or of one task |
//!
//! A change reads the settings, changes them and writes them back with the
//! revision it read. When someone else wrote meanwhile (`revision_conflict`),
//! it reads and applies the change once more. The commands go through
//! [`EgressApi`], implemented on the API client, and print through
//! [`super::egress_text`]: both are what the tests drive.

use std::path::Path;

use chrono::{DateTime, Utc};
use clap::Subcommand;
use futures::future::BoxFuture;
use narsor_model::domain::task_egress::{parse_shorthand, EgressEntry};

use super::commands::{CliError, Result};
use super::egress_text::{attempts_output, local_notice, status_output, REQUIRED_REFUSAL};
use super::remote::failure;
use super::task_text::safe_json_output;
use crate::api::{ApiClient, ClientError, ServerTarget};
use crate::config::Flags;
use crate::controller_protocol::{
    EgressAttemptsView, EgressEntryForm, SetTaskEgressRequest, TaskEgressView,
    TASK_EGRESS_REQUIRED, TASK_EGRESS_REVISION_CONFLICT,
};
use crate::domain::without_unsafe_chars;
use narsor_protocol::identifier::TaskId;

/// What `narsor-cli egress` can be asked to do.
#[derive(Debug, Subcommand)]
pub enum EgressCommand {
    /// Shows whether the filter is on, whether the platform administrator
    /// requires it, your own entries and the entries of the catalog sets.
    Status {
        /// Print the server's answer as JSON instead.
        #[arg(long)]
        json: bool,
    },

    /// Turns the filter on for task Pods created from now on.
    On {
        /// Print the settings after the change as JSON instead.
        #[arg(long)]
        json: bool,
    },

    /// Turns the filter off for task Pods created from now on. Refused
    /// while the platform administrator requires the filter.
    Off {
        /// Print the settings after the change as JSON instead.
        #[arg(long)]
        json: bool,
    },

    /// Adds own entries: `host` (port 443), `host:22,2222`, `*.example.org`
    /// (one label level) or `10.0.0.0/8:5432` (a CIDR needs ports).
    Add {
        /// The entries to add.
        #[arg(value_name = "ENTRY", required = true)]
        entries: Vec<String>,
        /// Print the settings after the change as JSON instead.
        #[arg(long)]
        json: bool,
    },

    /// Removes own entries. An entry of a catalog set changes only with a
    /// catalogue approval.
    Remove {
        /// The entries to remove, written as `add` takes them.
        #[arg(value_name = "ENTRY", required = true)]
        entries: Vec<String>,
        /// Print the settings after the change as JSON instead.
        #[arg(long)]
        json: bool,
    },

    /// Lists the blocked attempts of the instance, or of one task, the
    /// latest first.
    Attempts {
        /// Only the attempts of this task.
        #[arg(long, value_name = "TASK_ID")]
        task: Option<String>,
        /// Print the server's answer as JSON instead.
        #[arg(long)]
        json: bool,
    },
}

/// Runs one `narsor-cli egress` command.
pub async fn egress(
    command: EgressCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let client = crate::api::connect(target, state, flags)
        .await
        .map(crate::cli::remote::with_wake_notice)
        .map_err(CliError::failure)?;
    let output = operate(&client, command, Utc::now).await?;
    print!("{output}");
    Ok(())
}

/// The owner's task egress routes, as the commands use them: the API
/// client in `narsor-cli`, a fake in tests.
pub trait EgressApi: Send + Sync {
    /// The settings of the instance.
    fn control_task_egress(
        &self,
    ) -> BoxFuture<'_, std::result::Result<TaskEgressView, ClientError>>;

    /// Replaces the own settings.
    fn control_set_task_egress<'a>(
        &'a self,
        request: &'a SetTaskEgressRequest,
    ) -> BoxFuture<'a, std::result::Result<TaskEgressView, ClientError>>;

    /// The blocked attempts of the instance, or of `task`.
    fn control_task_egress_attempts<'a>(
        &'a self,
        task: Option<&'a TaskId>,
    ) -> BoxFuture<'a, std::result::Result<EgressAttemptsView, ClientError>>;
}

impl EgressApi for ApiClient {
    fn control_task_egress(
        &self,
    ) -> BoxFuture<'_, std::result::Result<TaskEgressView, ClientError>> {
        Box::pin(ApiClient::control_task_egress(self))
    }

    fn control_set_task_egress<'a>(
        &'a self,
        request: &'a SetTaskEgressRequest,
    ) -> BoxFuture<'a, std::result::Result<TaskEgressView, ClientError>> {
        Box::pin(ApiClient::control_set_task_egress(self, request))
    }

    fn control_task_egress_attempts<'a>(
        &'a self,
        task: Option<&'a TaskId>,
    ) -> BoxFuture<'a, std::result::Result<EgressAttemptsView, ClientError>> {
        Box::pin(ApiClient::control_task_egress_attempts(self, task))
    }
}

/// Runs one egress command on `api` and returns what it prints; `now` is
/// the clock the ages of the attempts are measured with.
pub async fn operate<A, N>(api: &A, command: EgressCommand, now: N) -> Result<String>
where
    A: EgressApi + ?Sized,
    N: Fn() -> DateTime<Utc>,
{
    match command {
        EgressCommand::Status { json } => {
            let view = read(api).await?;
            if json {
                return safe_json_output(&view);
            }
            Ok(status_output(&view))
        }
        EgressCommand::On { json } => change(api, json, |view| Ok(request(view, true, None))).await,
        EgressCommand::Off { json } => {
            change(api, json, |view| Ok(request(view, false, None))).await
        }
        EgressCommand::Add { entries, json } => {
            let entries = parse_entries(&entries)?;
            change(api, json, |view| Ok(added(view, &entries))).await
        }
        EgressCommand::Remove { entries, json } => {
            let entries = parse_entries(&entries)?;
            change(api, json, |view| removed(view, &entries)).await
        }
        EgressCommand::Attempts { task, json } => {
            let task = task
                .map(|task| {
                    TaskId::parse(task.as_str()).map_err(|_| {
                        CliError::usage(format!(
                            "'{}' is not a task id",
                            without_unsafe_chars(&task)
                        ))
                    })
                })
                .transpose()?;
            let attempts = api
                .control_task_egress_attempts(task.as_ref())
                .await
                .map_err(|error| failure("Could not read the blocked attempts", error))?;
            if json {
                return safe_json_output(&attempts);
            }
            // The notice for a local controller is best effort: the
            // attempts stand without it.
            let notice = api
                .control_task_egress()
                .await
                .map(|view| local_notice(view.applies_to))
                .unwrap_or_default();
            Ok(notice + &attempts_output(&attempts, now(), task.as_ref().map(TaskId::as_str)))
        }
    }
}

/// The settings of the instance.
async fn read<A: EgressApi + ?Sized>(api: &A) -> Result<TaskEgressView> {
    api.control_task_egress()
        .await
        .map_err(|error| failure("Could not read the egress settings", error))
}

/// Reads the settings, lets `edit` make the request from them and writes
/// it. A write based on a revision that someone else changed meanwhile is
/// read, edited and written once more.
async fn change<A, F>(api: &A, json: bool, edit: F) -> Result<String>
where
    A: EgressApi + ?Sized,
    F: Fn(&TaskEgressView) -> Result<SetTaskEgressRequest>,
{
    let mut retried = false;
    loop {
        let request = edit(&read(api).await?)?;
        match api.control_set_task_egress(&request).await {
            Ok(view) if json => return safe_json_output(&view),
            Ok(view) => return Ok(status_output(&view)),
            Err(ClientError::Refused { code, .. })
                if code == TASK_EGRESS_REVISION_CONFLICT && !retried =>
            {
                retried = true;
            }
            Err(ClientError::Refused { code, .. }) if code == TASK_EGRESS_REQUIRED => {
                return Err(CliError::failure(REQUIRED_REFUSAL));
            }
            Err(error) => return Err(failure("Could not change the egress settings", error)),
        }
    }
}

/// The request that keeps `view` and sets `enabled` and, when given, the
/// own entries.
fn request(
    view: &TaskEgressView,
    enabled: bool,
    own_entries: Option<Vec<EgressEntryForm>>,
) -> SetTaskEgressRequest {
    SetTaskEgressRequest {
        enabled,
        own_entries: own_entries.unwrap_or_else(|| view.own_entries.clone()),
        revision: view.revision,
    }
}

/// The entries as the command line wrote them; the first that is not an
/// entry is a usage error.
fn parse_entries(texts: &[String]) -> Result<Vec<EgressEntry>> {
    texts
        .iter()
        .map(|text| {
            parse_shorthand(text).map_err(|reason| {
                CliError::usage(format!(
                    "Not an egress entry: {}",
                    without_unsafe_chars(&reason)
                ))
            })
        })
        .collect()
}

/// What an entry allows: its kind, its target and its ports. Two entries
/// with the same meaning (`pypi.org` and `pypi.org:443`) are the same.
fn meaning(entry: &EgressEntry) -> (bool, &str, Vec<u16>) {
    let mut ports = entry.effective_ports();
    ports.sort_unstable();
    match entry {
        EgressEntry::Host { host, .. } => (false, host.as_str(), ports),
        EgressEntry::Cidr { cidr, .. } => (true, cidr.as_str(), ports),
    }
}

/// Whether the wire `form` is an entry with the meaning of `entry`.
fn is_same(form: &EgressEntryForm, entry: &EgressEntry) -> bool {
    EgressEntry::try_from(form.clone()).is_ok_and(|listed| meaning(&listed) == meaning(entry))
}

/// The request with `entries` added to the own entries; one already listed
/// is not added twice.
fn added(view: &TaskEgressView, entries: &[EgressEntry]) -> SetTaskEgressRequest {
    let mut own = view.own_entries.clone();
    for entry in entries {
        if !own.iter().any(|form| is_same(form, entry)) {
            own.push(EgressEntryForm::from(entry.clone()));
        }
    }
    request(view, view.enabled, Some(own))
}

/// The request with `entries` removed from the own entries. An entry that
/// is not an own entry fails the command before anything is written; one
/// of a catalog set names its set.
fn removed(view: &TaskEgressView, entries: &[EgressEntry]) -> Result<SetTaskEgressRequest> {
    let mut own = view.own_entries.clone();
    for entry in entries {
        match own.iter().position(|form| is_same(form, entry)) {
            Some(index) => {
                own.remove(index);
            }
            None => {
                let shown = without_unsafe_chars(&entry.to_string());
                let message = match view
                    .set_entries
                    .iter()
                    .find(|listed| is_same(&listed.entry, entry))
                {
                    Some(listed) => format!(
                        "'{shown}' belongs to set '{}': it changes only with a catalogue approval",
                        without_unsafe_chars(&listed.set)
                    ),
                    None => format!("'{shown}' is not one of your egress entries"),
                };
                return Err(CliError::failure(message));
            }
        }
    }
    Ok(request(view, view.enabled, Some(own)))
}
