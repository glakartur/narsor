//! `narsor task repo|workflows|validate|capabilities`: the registry of
//! repositories and the catalogue of workflows of the control plane, the way
//! the TUI's `R` and `n` use them (`/control/v1/repositories`, `/workflows`,
//! `/capabilities`).
//!
//! The listings are those of the approved catalogue. Adding and removing a
//! repository changes the owner's folder and no server
//! ([`add_repository`]). A workflow file is read here and its text
//! validated by the server; a task always runs a catalogue workflow.

use std::path::Path;

use clap::Subcommand;
use narsor_catalog_client::{Error, NewRepository, OwnerFolder, RepositoryChange};

use crate::api::ApiClient;
use crate::domain::without_unsafe_chars;

use super::commands::{CliError, Result};
use super::control_text::{
    capabilities_lines, repository_header, repository_row, validation_lines, workflow_lines,
};
use super::remote::failure;

/// `narsor task repo …`.
#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Lists the repositories of the approved catalogue, ordered by id.
    List,
    /// Shows every registered field.
    Show {
        /// The repository identifier.
        #[arg(value_name = "ID")]
        id: String,
    },
    /// Registers a repository in your catalogue folder, under an id workflows
    /// can name. It needs an approval (`catalog approve`).
    Add {
        /// The identifier a workflow writes in `globals.workspaces.<name>.repository`.
        #[arg(value_name = "ID")]
        id: String,
        /// Anything `git clone` accepts: a URL, or — on a local daemon only —
        /// an absolute path.
        #[arg(long, value_name = "URL|PATH")]
        remote: String,
        /// Human-readable name. Defaults to the id.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Where the repository is hosted. Inferred from the remote when omitted.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// Branch used when a workflow declares no `ref` of its own.
        #[arg(long = "default-branch", value_name = "BRANCH")]
        default_branch: Option<String>,
        /// Free-form note about what the repository is.
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
    },
    /// Removes a repository from your catalogue folder. It needs an approval
    /// (`catalog approve`).
    Remove {
        /// The repository identifier.
        #[arg(value_name = "ID")]
        id: String,
    },
}

/// `repo list`: the repositories of the approved catalogue.
pub async fn list_repositories(client: &ApiClient) -> Result<()> {
    let listing = client
        .control_repositories()
        .await
        .map_err(|error| failure("Could not list the repositories", error))?;
    if listing.repositories.is_empty() && listing.unreadable.is_empty() {
        println!("No repositories registered.");
        return Ok(());
    }
    if !listing.repositories.is_empty() {
        println!("{}", repository_header());
        for repository in &listing.repositories {
            println!("{}", repository_row(repository));
        }
    }
    if listing.unreadable.is_empty() {
        return Ok(());
    }
    // Like `narsor repo list`: what loaded is shown, what did not is
    // named, and the exit code says the registry is not whole.
    for unreadable in &listing.unreadable {
        eprintln!("{}", without_unsafe_chars(unreadable));
    }
    Err(CliError::failure(format!(
        "{} registry entr(y/ies) could not be read; they are named above.",
        listing.unreadable.len()
    )))
}

/// `repo show`: one repository of the approved catalogue.
pub async fn show_repository(client: &ApiClient, id: &str) -> Result<()> {
    let listing = client
        .control_repositories()
        .await
        .map_err(|error| failure("Could not read the repository registry", error))?;
    let entry = listing
        .repositories
        .iter()
        .find(|repository| repository.id == id)
        .ok_or_else(|| CliError::failure(format!("Repository '{id}' is not registered.")))?;
    println!("Repository:     {}", entry.id);
    println!("Name:           {}", entry.name);
    println!("Provider:       {}", entry.provider);
    println!("Remote:         {}", entry.remote);
    println!(
        "Default branch: {}",
        entry.default_branch.as_deref().unwrap_or("-")
    );
    println!(
        "Description:    {}",
        entry.description.as_deref().unwrap_or("-")
    );
    Ok(())
}

/// What a command prints after a change in the owner's folder.
pub(super) const APPROVAL_NEEDED: &str = "The instance does not have this change before an \
     approval: `narsor-cli catalog approve`.\n";

/// `repo add`: a new file in the owner's folder. Gives the text to print.
pub fn add_repository(folder: &OwnerFolder, repository: NewRepository) -> Result<String> {
    edited("Registered", folder.add_repository(repository))
}

/// `repo remove`, as [`add_repository`].
pub fn remove_repository(folder: &OwnerFolder, id: &str) -> Result<String> {
    edited("Removed", folder.remove_repository(id))
}

fn edited(what: &str, change: std::result::Result<RepositoryChange, Error>) -> Result<String> {
    let change = change.map_err(|error| CliError::failure(error.to_string()))?;
    Ok(format!(
        "{what} repository '{}' ({}) in {}.\n{APPROVAL_NEEDED}",
        change.id, change.remote, change.folder
    ))
}

/// `narsor task workflows` — the workflows a task can be created from.
pub async fn workflows(client: &ApiClient) -> Result<()> {
    let listing = client
        .control_workflows()
        .await
        .map_err(|error| failure("Could not list the workflows", error))?;
    if listing.workflows.is_empty() {
        println!("No workflows.");
    }
    for workflow in &listing.workflows {
        for line in workflow_lines(workflow) {
            println!("{}", line.text);
        }
    }
    Ok(())
}

/// `narsor task validate <PATH>` — every violation of a workflow file. This
/// client reads the file and sends its text: no server opens a path. Fails
/// when there is a violation.
pub async fn validate(client: &ApiClient, path: &Path) -> Result<()> {
    let source = read_workflow_file(path)?;
    let verdict = client
        .control_validate_workflow(&source)
        .await
        .map_err(|error| failure("The file could not be validated", error))?;
    for line in validation_lines(&verdict) {
        println!("{}", line.text);
    }
    if verdict.valid {
        Ok(())
    } else {
        Err(CliError::failure(format!(
            "'{}' is not a valid workflow definition.",
            path.display()
        )))
    }
}

/// `narsor task capabilities` — what the control plane offers.
pub async fn capabilities(client: &ApiClient) -> Result<()> {
    let view = client
        .control_capabilities()
        .await
        .map_err(|error| failure("Could not read the capabilities", error))?;
    for line in capabilities_lines(&view) {
        println!("{}", line.text);
    }
    Ok(())
}

/// The text of a workflow file on this machine, `~/` expanded.
pub(super) fn read_workflow_file(path: &Path) -> Result<String> {
    let expanded = match (path.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => std::path::PathBuf::from(home).join(rest),
        _ => path.to_path_buf(),
    };
    std::fs::read_to_string(&expanded)
        .map_err(|error| CliError::usage(format!("Cannot read '{}': {error}", path.display())))
}
