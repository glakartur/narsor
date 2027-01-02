//! `narsor-cli catalog …`: the approval of the owner's catalogue.
//!
//! | command | what |
//! | --- | --- |
//! | `status` | the instance, the folder, and what waits |
//! | `diff` | what an approval would change, with the complete texts |
//! | `check` | fetches the catalog sets and looks for new versions |
//! | `approve [--sets]` | shows the differences, asks once, builds and activates |
//! | `download` | brings the approved catalogue into the folder |
//! | `resolve <ITEM>` | closes the conflict of an item |
//! | `restore` | activates the previous version again |
//! | `set add|edit|show` | adds, changes or shows one catalog set (see `catalog_set`) |
//!
//! The rules are in [`narsor_catalog_client`]; this module decides what to
//! ask and when. It talks to the owner through [`Terminal`], which is what
//! the tests replace. A question always stands below the instance, the folder
//! and its base version. There is no option that answers a question: without
//! a terminal nothing is approved.

use std::io::{self, IsTerminal as _, Write as _};
use std::path::Path;
use std::sync::Arc;

use clap::Subcommand;
use futures::future::BoxFuture;
use narsor_catalog_client::{
    BaseView, CatalogueClient, Choice, ClientOptions, ConsentId, ConsentKind, Error, JobResult,
    Overview, Prompts, Proposal, Selection, Shown, StopSignals, Waiting,
};

use super::catalog_set;
use super::catalog_text as text;
use super::commands::{CliError, Result};
use super::secret::SecretApi;
use super::EXIT_PROPOSAL;
use crate::api::{ApiClient, ServerTarget};
use crate::config::{Flags, Resolved};

/// What `narsor-cli catalog` can be asked to do.
#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// Shows the instance, your folder, and what waits for you.
    Status,

    /// Shows what an approval would change, with the texts of the files.
    /// Exit code 0: nothing; 3: there are changes.
    Diff {
        /// Leave out a part: `own` (your folder), the prefix of a catalog
        /// set, or `runtime-runner` / `runtime-automation` (new versions for
        /// that image; `<prefix>/runtime-runner` for the runtime of a set).
        /// May be given more than once.
        #[arg(long, value_name = "SOURCE|ITEM")]
        without: Vec<Choice>,
    },

    /// Fetches the catalog sets and looks for new versions of tools and base
    /// images. In a terminal it asks before it fetches a repository or runs a
    /// script for the first time.
    Check,

    /// Shows the differences, asks once, builds the images that changed and
    /// activates the catalogue. It needs a terminal.
    Approve {
        /// Fetch the catalog sets first.
        #[arg(long)]
        sets: bool,
        /// Leave out a part: `own` (your folder), the prefix of a catalog
        /// set, or `runtime-runner` / `runtime-automation` (new versions for
        /// that image; `<prefix>/runtime-runner` for the runtime of a set).
        /// May be given more than once.
        #[arg(long, value_name = "SOURCE|ITEM")]
        without: Vec<Choice>,
    },

    /// Brings the approved catalogue into your folder. Your own changes stay.
    Download,

    /// Closes the conflict of an item: your file, as it is now, is the one to
    /// approve.
    Resolve {
        /// The item as `catalog status` names it, such as `workflow/build`.
        #[arg(value_name = "ITEM")]
        item: String,
    },

    /// Shows what the previous version changes, asks, and activates it again.
    /// It needs a terminal.
    Restore,

    /// Adds a catalog set to your `catalog-sets.yaml`, changes one, or shows
    /// one with its slots and secrets.
    Set {
        /// What to do.
        #[command(subcommand)]
        command: catalog_set::SetCommand,
    },
}

const NOTHING_TO_APPROVE: &str = "\nThere is nothing to approve: the active version is the same.\n";

/// The owner at their terminal.
pub trait Terminal: Send + Sync {
    /// Whether the owner sees the text and can answer.
    fn is_interactive(&self) -> bool;

    fn show(&self, text: &str);

    /// Asks and reads one line; the empty text at the end of the input.
    fn ask(&self, question: &str) -> BoxFuture<'_, io::Result<String>>;
}

/// Standard input and output.
pub struct StdTerminal;

impl Terminal for StdTerminal {
    fn is_interactive(&self) -> bool {
        // Standard output too: the owner must see what they agree to.
        io::stdin().is_terminal() && io::stdout().is_terminal()
    }

    fn show(&self, text: &str) {
        print!("{text}");
        let _ = io::stdout().flush();
    }

    fn ask(&self, question: &str) -> BoxFuture<'_, io::Result<String>> {
        // What was typed before the question is no answer to it.
        // SAFETY: it only drops the unread input of the terminal.
        unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
        self.show(question);
        Box::pin(async {
            // On a thread of its own: a signal ends the program while it
            // still waits for a line.
            tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                io::stdin().read_line(&mut line).map(|_| line)
            })
            .await
            .map_err(io::Error::other)?
        })
    }
}

/// The catalogue client of the configured instance.
fn catalogue_client(
    config: &Resolved,
    server_url: Option<&str>,
    api: ApiClient,
) -> CatalogueClient {
    CatalogueClient::new(ClientOptions::of(config, server_url, Arc::new(api)))
}

/// Runs one `narsor-cli catalog` command.
pub async fn catalog(
    command: CatalogCommand,
    target: &ServerTarget,
    config: &Resolved,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    if needs_terminal(&command) {
        require_terminal(&command, &StdTerminal)?;
    }
    let api = super::remote::client(target, state, flags).await?;
    let client = catalogue_client(config, target.server.as_deref(), api.clone());
    let mut signals = StopSignals::listen()
        .map_err(|error| CliError::failure(format!("cannot listen for signals: {error}")))?;
    let instance = super::secret::Instance::new(api, client.clone());
    let work = operate_with(&client, Some(&instance), command, &StdTerminal);
    match client.until_signal(&mut signals, work).await {
        Ok(result) => result,
        Err(signal) => {
            let result = client.job().and_then(|job| job.result);
            Err(CliError {
                message: match result {
                    Some(result) => format!("\nStopped. {}", text::job_result(&result)),
                    None => "\nStopped.".to_string(),
                },
                exit_code: signal.exit_code(),
            })
        }
    }
}

/// The note at the creation of a task (R23), on stderr. A problem with it is
/// no problem of the task, so it stays silent.
pub(super) async fn note_unapproved_changes(
    config: &Resolved,
    server_url: Option<&str>,
    api: &ApiClient,
) {
    let client = catalogue_client(config, server_url, api.clone());
    if let Ok(Some(note)) = client.folder_note().await {
        eprintln!("{}", text::folder_note(&note));
    }
}

fn needs_terminal(command: &CatalogCommand) -> bool {
    matches!(
        command,
        CatalogCommand::Approve { .. } | CatalogCommand::Restore
    )
}

fn require_terminal(command: &CatalogCommand, terminal: &dyn Terminal) -> Result<()> {
    if terminal.is_interactive() {
        return Ok(());
    }
    Err(CliError::usage(match command {
        CatalogCommand::Restore => {
            "`catalog restore` shows what the previous version changes and asks, so it needs a \
             terminal."
        }
        _ => {
            "This command shows the differences and asks, so it needs a terminal. Without one, \
             `narsor-cli catalog diff` shows them."
        }
    }))
}

pub(super) fn cli_error(error: Error) -> CliError {
    CliError::failure(match error {
        Error::NewAddress { known, now } => format!(
            "This computer knows the instance as {known}, and it is now {now}. Accept the new \
             address in a terminal: `narsor-cli catalog approve` asks."
        ),
        error => error.to_string(),
    })
}

/// Ends a command whose reason is already on the terminal.
fn stopped(exit_code: i32) -> CliError {
    CliError {
        message: String::new(),
        exit_code,
    }
}

/// Runs `command` with `client` and `terminal`.
pub async fn operate(
    client: &CatalogueClient,
    command: CatalogCommand,
    terminal: &dyn Terminal,
) -> Result<()> {
    operate_with(client, None, command, terminal).await
}

/// [`operate`] with the secret routes of the instance, which `catalog set`
/// uses to tell which secrets have a value.
pub async fn operate_with(
    client: &CatalogueClient,
    secrets: Option<&dyn SecretApi>,
    command: CatalogCommand,
    terminal: &dyn Terminal,
) -> Result<()> {
    if needs_terminal(&command) {
        require_terminal(&command, terminal)?;
    }
    let owner = Owner { client, terminal };
    match command {
        CatalogCommand::Status => owner.status().await,
        CatalogCommand::Diff { without } => owner.diff(&Selection::without(without)).await,
        CatalogCommand::Check => owner.check().await,
        CatalogCommand::Approve { sets, without } => {
            owner.approve(sets, &Selection::without(without)).await
        }
        CatalogCommand::Download => owner.download().await,
        CatalogCommand::Resolve { item } => owner.resolve(&item).await,
        CatalogCommand::Restore => owner.restore().await,
        CatalogCommand::Set { command } => {
            catalog_set::operate(client, secrets, command, terminal).await
        }
    }
}

/// One command of the owner.
struct Owner<'a> {
    client: &'a CatalogueClient,
    terminal: &'a dyn Terminal,
}

impl Owner<'_> {
    fn show(&self, text: impl AsRef<str>) {
        self.terminal.show(text.as_ref());
    }

    async fn ask(&self, question: &str) -> Result<String> {
        let answer = self.terminal.ask(question).await;
        let answer = answer
            .map_err(|error| CliError::failure(format!("cannot read the answer: {error}")))?;
        Ok(answer.trim().to_lowercase())
    }

    /// Only a clear yes is one.
    async fn confirms(&self, question: &str) -> Result<bool> {
        let answer = self.ask(&format!("\n{question} [y/N] ")).await?;
        Ok(matches!(answer.as_str(), "y" | "yes"))
    }

    async fn refresh(&self, selection: &Selection) -> Result<Overview> {
        self.client.refresh(selection).await.map_err(cli_error)
    }

    /// The present state with its header, after the question about a new
    /// address (S7).
    async fn look(&self, selection: &Selection) -> Result<Overview> {
        let overview = self.refresh(selection).await?;
        self.show(text::header(&overview));
        let Some(address) = overview.new_address.clone() else {
            return Ok(overview);
        };
        if !self.terminal.is_interactive() {
            return Err(cli_error(Error::NewAddress {
                known: address.known,
                now: address.now,
            }));
        }
        self.show(text::new_address(&overview));
        if !self.confirms(text::ADDRESS_QUESTION).await? {
            return Err(CliError::failure("Nothing was done."));
        }
        self.client
            .accept_address(&address)
            .await
            .map_err(cli_error)?;
        let overview = self.refresh(selection).await?;
        self.show(format!("\n{}", text::header(&overview)));
        Ok(overview)
    }

    async fn status(&self) -> Result<()> {
        let overview = self.refresh(&Selection::default()).await?;
        self.show(text::header(&overview));
        if overview.new_address.is_some() {
            self.show(text::new_address(&overview));
            self.show("`narsor-cli catalog approve` asks whether you accept it.\n");
            return Ok(());
        }
        if overview.lacks_catalogue {
            self.show(text::no_folder(&overview));
        }
        self.show(text::status(&overview));
        let waits = overview.proposal.as_ref().filter(|it| !it.is_up_to_date);
        if let Some(proposal) = waits {
            self.show(text::blockers(&proposal.blockers));
        }
        Ok(())
    }

    async fn diff(&self, selection: &Selection) -> Result<()> {
        let overview = self.look(selection).await?;
        if overview.lacks_catalogue {
            self.show(text::no_folder(&overview));
        }
        self.show(text::conflicts(&overview.conflicts));
        let Some(proposal) = &overview.proposal else {
            return Ok(());
        };
        self.show(text::proposal(&overview, proposal, false));
        let blockers = blockers(proposal, selection);
        if proposal.is_up_to_date && blockers == proposal.blockers {
            self.show(NOTHING_TO_APPROVE);
            return Ok(());
        }
        self.show(text::blockers(&blockers));
        Err(stopped(EXIT_PROPOSAL))
    }

    // -----------------------------------------------------------------
    // The check
    // -----------------------------------------------------------------

    async fn check(&self) -> Result<()> {
        let selection = Selection::default();
        let mut overview = self.look(&selection).await?;
        if !overview.has_folder {
            return Err(CliError::failure(text::no_folder(&overview).trim()));
        }
        let mut refused = Vec::new();
        self.ask_consents(&overview, &selection, &mut refused, |_| true)
            .await?;
        let checked = loop {
            let checked = self.fetch().await?;
            overview = self.refresh(&selection).await?;
            // The fetch can bring scripts. Their versions can be read only
            // after a consent, by another check.
            let has_agreed = self
                .ask_consents(&overview, &selection, &mut refused, |_| true)
                .await?;
            if !has_agreed {
                break checked;
            }
        };
        self.show(text::status(&overview));
        if checked.is_empty() {
            Ok(())
        } else {
            Err(CliError::failure(
                "The check could not do everything; the problems are above.",
            ))
        }
    }

    /// Fetches the sets and reads the versions. Gives what did not work.
    async fn fetch(&self) -> Result<String> {
        self.show("\nThe sets are fetched and new versions are read…\n");
        let prompts = if self.terminal.is_interactive() {
            Prompts::Ask
        } else {
            Prompts::Never
        };
        let checked = self.client.check(prompts).await.map_err(cli_error)?;
        Ok(text::check_problems(&checked.problems))
    }

    /// Asks about each waiting item that `is_asked` takes, one question for
    /// each, with its complete text. A no goes into `refused`, which is not
    /// asked again. Whether the owner agreed to something.
    async fn ask_consents(
        &self,
        overview: &Overview,
        selection: &Selection,
        refused: &mut Vec<ConsentId>,
        is_asked: impl Fn(&Waiting) -> bool,
    ) -> Result<bool> {
        if !self.terminal.is_interactive() {
            return Ok(false);
        }
        let mut agreed = Vec::new();
        let proposal = overview.proposal.as_ref();
        for waiting in proposal.map_or(&[][..], |proposal| &proposal.waiting) {
            if refused.contains(&waiting.id) || !is_asked(waiting) {
                continue;
            }
            self.show(text::consent(waiting));
            if self.confirms(&text::consent_question(waiting)).await? {
                agreed.push(waiting.id.clone());
            } else {
                refused.push(waiting.id.clone());
            }
        }
        if agreed.is_empty() {
            return Ok(false);
        }
        self.client
            .agree(selection, &agreed)
            .await
            .map_err(cli_error)?;
        Ok(true)
    }

    // -----------------------------------------------------------------
    // The approval
    // -----------------------------------------------------------------

    async fn approve(&self, mut sets: bool, selection: &Selection) -> Result<()> {
        loop {
            let overview = self.look(selection).await?;
            if overview.unsent.is_some() {
                if self.settle_unsent(&overview).await? {
                    return Ok(());
                }
                continue;
            }
            if overview.lacks_catalogue {
                return self.offer_folder(&overview).await;
            }
            if !overview.conflicts.is_empty() {
                self.show(text::conflicts(&overview.conflicts));
                return Err(CliError::failure(
                    "Nothing was approved: resolve each conflict first.",
                ));
            }
            if matches!(overview.base, BaseView::Newer { .. }) {
                self.offer_merge().await?;
                continue;
            }
            if std::mem::take(&mut sets) {
                self.ask_consents(&overview, selection, &mut Vec::new(), |waiting| {
                    waiting.kind == ConsentKind::FetchRepository
                        && selection.includes(&Choice::Set(waiting.item.to_string()))
                })
                .await?;
                let problems = self.fetch().await?;
                self.show(&problems);
                self.show("\n");
                continue;
            }
            let Some(proposal) = &overview.proposal else {
                return Err(CliError::failure("There is nothing to approve."));
            };
            self.show(text::proposal(&overview, proposal, true));
            let blockers = blockers(proposal, selection);
            if proposal.is_up_to_date && blockers == proposal.blockers {
                self.show(NOTHING_TO_APPROVE);
                return Ok(());
            }
            if !blockers.is_empty() {
                self.show(text::blockers(&blockers));
                return Err(CliError::failure("Nothing was approved."));
            }
            match self.decide(&overview, proposal).await? {
                Decision::Approve => {}
                Decision::Skip => {
                    self.skip_upstream(proposal, selection).await?;
                    continue;
                }
                Decision::Leave => return Err(CliError::failure("Nothing was approved.")),
            }
            let agreed: Vec<ConsentId> = proposal
                .needed_consents()
                .map(|waiting| waiting.id.clone())
                .collect();
            let started = self.client.approve(&proposal.id, selection, &agreed).await;
            match started {
                Ok(()) => {}
                Err(error @ Error::Changed) => {
                    self.show(format!("\nNothing was approved: {error}.\n\n"));
                    continue;
                }
                Err(error) => return Err(cli_error(error)),
            }
            let result = self.follow().await?;
            if is_active(&result) {
                self.show(format!("{}\n", text::job_result(&result)));
                return Ok(());
            }
            // Another computer was faster: the next round offers the merge.
            let now = self.refresh(selection).await;
            if matches!(now, Ok(now) if matches!(now.base, BaseView::Newer { .. })) {
                self.show(format!("{}\n\n", text::job_result(&result)));
                continue;
            }
            return Err(CliError::failure(text::job_result(&result)));
        }
    }

    /// The one question of an approval. It repeats what is approved where,
    /// because the differences above can be long.
    async fn decide(&self, overview: &Overview, proposal: &Proposal) -> Result<Decision> {
        self.show(format!("\n{}", text::header(overview)));
        let question = text::approval_question(proposal);
        if !proposal.upstream.iter().any(|item| item.is_selected) {
            return Ok(if self.confirms(&question).await? {
                Decision::Approve
            } else {
                Decision::Leave
            });
        }
        let question =
            format!("\n{question} `s` skips the new versions until others come. [y/s/N] ");
        Ok(match self.ask(&question).await?.as_str() {
            "y" | "yes" => Decision::Approve,
            "s" | "skip" => Decision::Skip,
            _ => Decision::Leave,
        })
    }

    /// Skips the new versions that the owner saw. When they are not the same
    /// any more, the next round shows the new ones.
    async fn skip_upstream(&self, proposal: &Proposal, selection: &Selection) -> Result<()> {
        let selected = proposal.upstream.iter().filter(|item| item.is_selected);
        let runtimes: Vec<_> = selected
            .filter_map(|item| match &item.choice {
                Choice::Upstream(runtime) => Some(runtime.clone()),
                _ => None,
            })
            .collect();
        let skipped = self
            .client
            .skip_upstream(&proposal.id, selection, &runtimes)
            .await;
        match skipped {
            Ok(()) => {
                for runtime in runtimes {
                    self.show(format!("\nSkipped the new versions for {runtime}.\n\n"));
                }
                Ok(())
            }
            Err(error @ Error::Changed) => {
                self.show(format!("\nNothing was skipped: {error}.\n\n"));
                Ok(())
            }
            Err(error) => Err(cli_error(error)),
        }
    }

    /// Prints the output of the job until it ends.
    async fn follow(&self) -> Result<JobResult> {
        let lost = || CliError::failure("the approval ended without a result");
        let mut job = self.client.follow_job().ok_or_else(lost)?;
        let mut printed = 0;
        loop {
            let view = job.borrow_and_update().clone();
            let new = usize::try_from(view.output_lines - printed).unwrap_or(usize::MAX);
            let first = view.output.len().saturating_sub(new);
            for line in view.output.iter().skip(first) {
                self.show(format!("  {line}\n"));
            }
            printed = view.output_lines;
            if let Some(result) = view.result {
                return Ok(result);
            }
            job.changed().await.map_err(|_| lost())?;
        }
    }

    /// Asks about the finished version that was not sent (S4). `true`: it was
    /// sent, and is active.
    async fn settle_unsent(&self, overview: &Overview) -> Result<bool> {
        let unsent = overview.unsent.as_ref().expect("the caller found one");
        self.show(text::unsent(unsent));
        self.show(format!("\n{}", text::header(overview)));
        let question = if unsent.refusal.is_some() {
            "\n[d]iscard this version, or decide [L]ater? "
        } else {
            "\n[s]end this version, [d]iscard it, or decide [L]ater? "
        };
        match self.ask(question).await?.as_str() {
            "s" | "send" if unsent.refusal.is_none() => {
                self.client
                    .send_unsent(unsent.built_at)
                    .await
                    .map_err(cli_error)?;
                let result = self.follow().await?;
                if !is_active(&result) {
                    return Err(CliError::failure(text::job_result(&result)));
                }
                self.show(format!("{}\n", text::job_result(&result)));
                if unsent.folder_differs {
                    self.show(
                        "Your folder has other changes: `narsor-cli catalog approve` shows \
                         them.\n",
                    );
                }
                Ok(true)
            }
            "d" | "discard" => {
                self.client
                    .discard_unsent(unsent.built_at)
                    .await
                    .map_err(cli_error)?;
                self.show("The version was discarded.\n\n");
                Ok(false)
            }
            _ => Err(CliError::failure(
                "Nothing was approved: the finished version still waits.",
            )),
        }
    }

    /// Offers what an owner without a catalogue in the folder can do (S6).
    async fn offer_folder(&self, overview: &Overview) -> Result<()> {
        self.show("\nThere is no catalogue in the folder.\n");
        let can_download = overview.active.is_some();
        let question = if can_download {
            "\n[d]ownload the approved catalogue, create an [e]xample, or do [N]othing? "
        } else {
            "\nCreate an [e]xample catalogue there, or do [N]othing? "
        };
        match self.ask(question).await?.as_str() {
            "d" | "download" if can_download => self.bring().await,
            "e" | "example" => {
                let folder = self.client.owner_folder();
                let report = folder.create_example().map_err(cli_error)?;
                self.show(text::example(&report));
                Ok(())
            }
            _ => Err(CliError::failure("Nothing was done.")),
        }
    }

    /// Offers to bring in what another computer approved. Open conflicts end
    /// the command.
    async fn offer_merge(&self) -> Result<()> {
        self.show(
            "\nThe folder does not have the changes of the newer version. A merge writes them \
             into it. Your own changes stay, and an item that both sides changed is not \
             written.\n",
        );
        if !self.confirms(text::MERGE_QUESTION).await? {
            return Err(CliError::failure(
                "Nothing was approved: merge the active version first.",
            ));
        }
        self.bring_newer().await?;
        self.show("\n");
        Ok(())
    }

    async fn bring_newer(&self) -> Result<()> {
        let report = self.client.merge().await.map_err(cli_error)?;
        self.show(text::merged(&report));
        self.end_with_conflicts(report.conflicts.len())
    }

    fn end_with_conflicts(&self, conflicts: usize) -> Result<()> {
        if conflicts == 0 {
            return Ok(());
        }
        Err(CliError::failure(format!(
            "{conflicts} open conflicts: `narsor-cli catalog diff` shows them, and `narsor-cli \
             catalog resolve <ITEM>` closes one."
        )))
    }

    // -----------------------------------------------------------------
    // The other actions
    // -----------------------------------------------------------------

    async fn download(&self) -> Result<()> {
        let overview = self.look(&Selection::default()).await?;
        self.show("\n");
        match overview.base {
            BaseView::Newer { .. } => self.bring_newer().await,
            BaseView::Current { .. } => {
                self.show("The folder already has the active version, with your own changes.\n");
                self.end_with_conflicts(overview.conflicts.len())
            }
            _ => self.bring().await,
        }
    }

    async fn bring(&self) -> Result<()> {
        let report = self.client.download().await.map_err(cli_error)?;
        self.show(text::merged(&report));
        self.show(
            "No downloaded script runs on this computer before you agree to it: `narsor-cli \
             catalog check` asks.\n",
        );
        self.end_with_conflicts(report.conflicts.len())
    }

    async fn resolve(&self, item: &str) -> Result<()> {
        self.look(&Selection::default()).await?;
        self.client.resolve(item).await.map_err(cli_error)?;
        let left = self.refresh(&Selection::default()).await?.conflicts;
        self.show("\nThe conflict is closed: your file is the one to approve.\n");
        if left.is_empty() {
            self.show("Next: `narsor-cli catalog approve`.\n");
        }
        for conflict in left {
            self.show(format!("Still open: {}\n", conflict.item));
        }
        Ok(())
    }

    async fn restore(&self) -> Result<()> {
        let overview = self.look(&Selection::default()).await?;
        let preview = self.client.restore_preview().await.map_err(cli_error)?;
        self.show(text::restore(&preview));
        self.show(format!("\n{}", text::header(&overview)));
        if !self.confirms(&text::restore_question(&preview)).await? {
            return Err(CliError::failure("Nothing was changed."));
        }
        let version = self
            .client
            .restore(&preview.expected)
            .await
            .map_err(cli_error)?;
        self.show(format!(
            "Version {} is active, with the content of version {}. `narsor-cli catalog diff` \
             shows how your folder differs from it.\n",
            version.number, preview.previous.number
        ));
        Ok(())
    }
}

enum Decision {
    Approve,
    Skip,
    Leave,
}

fn is_active(result: &JobResult) -> bool {
    matches!(
        result,
        JobResult::Approved { .. } | JobResult::Superseded { .. }
    )
}

/// The reasons against an approval of `selection`. The client ignores a set
/// that is not registered, because a window can still leave one out that the
/// owner removed. Here the owner typed it, so it is a typing error.
fn blockers(proposal: &Proposal, selection: &Selection) -> Vec<Shown> {
    let is_known = |choice: &Choice| proposal.sources.iter().any(|it| it.choice == *choice);
    let unknown = selection.without.iter().filter_map(|choice| match choice {
        Choice::Set(prefix) if !is_known(choice) => {
            Some(Shown::line(format!("there is no catalog set '{prefix}'")))
        }
        _ => None,
    });
    unknown.chain(proposal.blockers.iter().cloned()).collect()
}
