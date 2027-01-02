//! The text `narsor-cli catalog …` prints: pure functions of what the
//! catalogue client returns. The TUI shows the ones that name no command.
//!
//! Every text of a catalogue, of git or of a server arrives as a
//! [`Shown`](narsor_catalog_client::Shown) and is printed as it is. A line of
//! a file is always indented behind a sign, so that no file can look like a
//! question of this program.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use narsor_catalog_client::{
    BaseView, Change, Conflict, ConsentKind, ExampleReport, FileDifference, FolderNote,
    ItemDifference, JobResult, LineKind, MergeReport, Overview, ProblemView, Proposal,
    RestorePreview, SecretNeed, Shown, ShownLine, SourceConfig, SourceDifferences, SourceView,
    UnsentView, UpstreamView, Waiting,
};

/// The equal lines that are shown around a changed one.
const CONTEXT: usize = 3;

/// A text whose removed and added lines of a comparison are known by their
/// kind, not found again by their look. The TUI paints them. [`Marked::into_text`]
/// gives the plain text that `narsor-cli` prints, byte for byte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marked {
    text: String,
    /// The lines (counted from 0) that are removed or added, in order.
    marks: Vec<(usize, LineKind)>,
}

impl Marked {
    /// A text without a removed or added line.
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            marks: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Adds lines that are neither removed nor added.
    pub fn push_str(&mut self, text: &str) {
        self.text.push_str(text);
    }

    /// Adds the text and the marks of `other`.
    pub fn push_marked(&mut self, other: Self) {
        let first = self.text.matches('\n').count();
        self.marks
            .extend(other.marks.into_iter().map(|(at, kind)| (first + at, kind)));
        self.text.push_str(&other.text);
    }

    /// Adds one line, with its line feed.
    fn push_line(&mut self, kind: LineKind, line: &str) {
        if kind != LineKind::Same {
            self.marks.push((self.text.matches('\n').count(), kind));
        }
        self.text.push_str(line);
        self.text.push('\n');
    }

    /// The plain text.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn into_text(self) -> String {
        self.text
    }

    /// The kind of every line of the text, as `str::lines` counts them.
    pub fn kinds(&self) -> Vec<LineKind> {
        let mut kinds = vec![LineKind::Same; self.text.lines().count()];
        for (at, kind) in &self.marks {
            if let Some(slot) = kinds.get_mut(*at) {
                *slot = *kind;
            }
        }
        kinds
    }
}

impl std::fmt::Write for Marked {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.text.push_str(text);
        Ok(())
    }
}

/// A moment, as every text of the catalogue shows it.
pub fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// The instance, the folder and its base: they stand above everything that
/// the owner confirms.
pub fn header(overview: &Overview) -> String {
    let active = match &overview.active {
        Some(version) => format!(
            "version {} of {} ({})",
            version.number,
            time(version.activated_at),
            version.digest
        ),
        None => "no approved catalogue yet".to_string(),
    };
    let folder = if overview.has_folder {
        overview.folder.to_string()
    } else {
        format!("{} (does not exist)", overview.folder)
    };
    let base = if overview.new_address.is_some() {
        "not read before you accept the new address".to_string()
    } else {
        match &overview.base {
            BaseView::None => "none: this folder was not approved or downloaded here".to_string(),
            BaseView::Current { number } => format!("version {number}, the active one"),
            BaseView::Newer { number } => {
                format!("version {number}; another computer approved a newer one")
            }
            BaseView::OtherHistory { number } => format!(
                "version {number}, which the server does not know: it has an older or another \
                 history"
            ),
        }
    };
    format!(
        "Instance:      {}\nAddress:       {}\nActive:        {active}\nFolder:        {folder}\n\
         Based on:      {base}\n",
        overview.instance, overview.address
    )
}

/// The two addresses of an instance that moved (S7).
pub fn new_address(overview: &Overview) -> String {
    match &overview.new_address {
        Some(address) => format!(
            "\nThis computer knows the instance under another address:\n  known: {}\n  now:   {}\n\
             Accept the new address only when you know why it changed.\n",
            address.known, address.now
        ),
        None => String::new(),
    }
}

/// What a folder that does not exist, or is empty, needs.
pub fn no_folder(overview: &Overview) -> String {
    let download = if overview.active.is_some() {
        " It also offers to download the approved one."
    } else {
        ""
    };
    format!(
        "\nThere is no catalogue in the folder. `narsor-cli catalog approve` offers an \
         example.{download}\n"
    )
}

/// `catalog status`: what waits, without the texts of the files.
pub fn status(overview: &Overview) -> String {
    let mut out = String::new();
    if let Some(unsent) = &overview.unsent {
        out.push_str(&unsent_lines(unsent));
        out.push_str("  `narsor-cli catalog approve` offers to send or to discard it.\n");
    }
    for conflict in &overview.conflicts {
        let _ = writeln!(out, "\nConflict: {}", conflict.item);
    }
    if !overview.conflicts.is_empty() {
        out.push_str("  `narsor-cli catalog diff` shows the texts of each side.\n");
    }
    if let Some(proposal) = &overview.proposal {
        out.push_str("\nChanges without an approval:\n");
        let mut is_empty = true;
        for source in &proposal.sources {
            for item in &source.items {
                is_empty = false;
                let _ = writeln!(
                    out,
                    "  {} {} ({})",
                    sign(item.change),
                    item.item,
                    source.label
                );
            }
        }
        for image in proposal.images.iter() {
            if let Some(reason) = &image.build {
                is_empty = false;
                let _ = writeln!(out, "  new image for {}: {reason}", image.name);
            }
        }
        if is_empty {
            out.push_str("  none\n");
        }
        out.push_str(&upstream(&proposal.upstream));
        if !proposal.waiting.is_empty() {
            out.push_str("\nWaits for your consent:\n");
            for waiting in &proposal.waiting {
                let _ = writeln!(out, "  {}", waiting_line(waiting));
            }
            out.push_str("  `narsor-cli catalog check` shows the complete texts and asks.\n");
        }
        out.push_str(&secrets(&proposal.secrets));
        out.push_str(&unused(proposal));
        out.push_str(&problems(&proposal.problems));
    }
    out.push_str(&last_check(overview));
    out.push_str(&left_out(overview));
    out
}

/// The question about the new address of an instance (S7).
pub const ADDRESS_QUESTION: &str = "Is it the same instance, and do you accept the new address?";

/// The question whether to bring a newer version into the folder.
pub const MERGE_QUESTION: &str = "Merge the active version now?";

/// The one question of an approval. A yes also gives the consents that the
/// approval needs.
pub fn approval_question(proposal: &Proposal) -> String {
    let scripts: Vec<&str> = proposal
        .needed_consents()
        .map(|waiting| waiting.item.as_str())
        .collect();
    if scripts.is_empty() {
        "Approve these changes?".to_string()
    } else {
        format!(
            "Approve these changes, and agree that the scripts of {} run on this computer?",
            scripts.join(", ")
        )
    }
}

/// The question about one consent, below [`consent`].
pub fn consent_question(waiting: &Waiting) -> String {
    match waiting.kind {
        ConsentKind::RunScripts => {
            format!("May the scripts of {} run on this computer?", waiting.item)
        }
        ConsentKind::FetchRepository => {
            format!("May git fetch {} with your access?", waiting.source)
        }
    }
}

/// The question of a restore, below [`restore`].
pub fn restore_question(preview: &RestorePreview) -> String {
    format!(
        "Activate the content of version {} again?",
        preview.previous.number
    )
}

/// What an approval would do, with the complete texts. `with_consent`: the
/// owner is asked about it next, so everything the consent covers is here.
pub fn proposal(overview: &Overview, proposal: &Proposal, with_consent: bool) -> String {
    marked_proposal(overview, proposal, with_consent).into_text()
}

/// [`proposal`], with the kind of each line.
pub fn marked_proposal(overview: &Overview, proposal: &Proposal, with_consent: bool) -> Marked {
    let needed: Vec<&Waiting> = proposal.needed_consents().collect();
    let shown_below: BTreeSet<&Shown> = needed
        .iter()
        .filter(|_| with_consent)
        .map(|waiting| &waiting.item)
        .collect();
    let mut out = sources(&proposal.sources, &shown_below);
    if !proposal.images.is_empty() {
        out.push_str("\nImages:\n");
        for image in &proposal.images {
            let _ = match &image.build {
                Some(reason) => writeln!(out, "  {}: a new image: {reason}", image.name),
                None => writeln!(out, "  {}: the approved image stays", image.name),
            };
        }
    }
    out.push_str(&local_files(proposal));
    out.push_str(&upstream(&proposal.upstream));
    if with_consent {
        for waiting in &needed {
            out.push_str(&consent(waiting));
        }
    }
    let others: Vec<&Waiting> = proposal
        .waiting
        .iter()
        .filter(|waiting| !(with_consent && waiting.blocks_approval))
        .collect();
    if !others.is_empty() {
        out.push_str("\nWaits for your consent:\n");
        for waiting in others {
            let _ = writeln!(out, "  {}", waiting_line(waiting));
        }
    }
    out.push_str(&secrets(&proposal.secrets));
    out.push_str(&unused(proposal));
    out.push_str(&left_out(overview));
    out.push_str(&problems(&proposal.problems));
    out
}

/// The reasons against an approval.
pub fn blockers(blockers: &[Shown]) -> String {
    let mut out = String::new();
    if !blockers.is_empty() {
        out.push_str("\nAn approval is not possible now:\n");
        for blocker in blockers {
            let _ = writeln!(out, "  - {blocker}");
        }
    }
    out
}

/// Everything that the consent to `waiting` covers.
pub fn consent(waiting: &Waiting) -> String {
    let mut out = match waiting.kind {
        ConsentKind::RunScripts => format!(
            "\nYour consent for {} ({}): its `version` script runs on this computer with your \
             rights, and its `install` script runs in the image build. All its files:\n",
            waiting.item, waiting.source
        ),
        ConsentKind::FetchRepository => format!(
            "\nYour consent for {}: git connects to this repository with your own access:\n",
            waiting.source
        ),
    };
    for text in &waiting.texts {
        let _ = writeln!(out, "  {}:", text.name);
        out.push_str(&complete(&text.text));
    }
    out
}

fn waiting_line(waiting: &Waiting) -> String {
    match waiting.kind {
        ConsentKind::RunScripts => format!("the scripts of {} ({})", waiting.item, waiting.source),
        ConsentKind::FetchRepository => format!("a fetch of {}", waiting.source),
    }
}

/// A finished version that was not sent (S4).
pub fn unsent(view: &UnsentView) -> String {
    marked_unsent(view).into_text()
}

/// [`unsent`], with the kind of each line.
pub fn marked_unsent(view: &UnsentView) -> Marked {
    let mut out = Marked::plain(unsent_lines(view));
    if view.refusal.is_none() {
        out.push_marked(sources(&view.sources, &BTreeSet::new()));
    }
    out
}

fn unsent_lines(view: &UnsentView) -> String {
    let base = match view.base {
        Some(number) => format!("version {number}"),
        None => "no approved catalogue".to_string(),
    };
    let mut out = format!(
        "\nAn approved version of {} was built and not sent. It was approved against {base}.\n",
        time(view.built_at)
    );
    if let Some(refusal) = &view.refusal {
        let _ = writeln!(out, "  It can only be discarded: {refusal}");
    } else if view.folder_differs {
        out.push_str(
            "  Your folder changed after that. A send takes the version you approved, not the \
             present files.\n",
        );
    }
    out
}

/// The open conflicts (S2), and the command that closes each.
pub fn conflicts(conflicts: &[Conflict]) -> String {
    let mut out = String::new();
    for conflict in conflicts {
        out.push_str(&conflict_texts(conflict));
        let _ = writeln!(
            out,
            "  Edit your file until it is what you want, then: narsor-cli catalog resolve '{}'",
            conflict.item
        );
    }
    out
}

/// The three texts of each file of `conflict`.
pub fn conflict_texts(conflict: &Conflict) -> String {
    let mut out = format!(
        "\nConflict: {} changed here and on another computer\n",
        conflict.item
    );
    for file in &conflict.files {
        let _ = writeln!(out, "  {}", file.path);
        for (side, text) in [
            ("before both changes", &file.base),
            ("your folder", &file.own),
            ("the active version", &file.other),
        ] {
            match text {
                Some(text) => {
                    let _ = writeln!(out, "  {side}:");
                    out.push_str(&complete(text));
                }
                None => {
                    let _ = writeln!(out, "  {side}: no file");
                }
            }
        }
    }
    out
}

pub fn restore(preview: &RestorePreview) -> String {
    marked_restore(preview).into_text()
}

/// [`restore`], with the kind of each line.
pub fn marked_restore(preview: &RestorePreview) -> Marked {
    let mut out = Marked::plain(format!(
        "\nThe content of version {} of {} becomes active again, as a new version, with its \
         images. Your folder does not change.\n",
        preview.previous.number,
        time(preview.previous.activated_at)
    ));
    out.push_marked(sources(&preview.sources, &BTreeSet::new()));
    out
}

pub fn merged(report: &MergeReport) -> String {
    let mut out = String::new();
    for path in &report.written {
        let _ = writeln!(out, "  written: {path}");
    }
    for path in &report.removed {
        let _ = writeln!(out, "  removed: {path}");
    }
    if report.written.is_empty() && report.removed.is_empty() {
        out.push_str("  no file changed\n");
    }
    for item in &report.conflicts {
        let _ = writeln!(out, "  conflict, not changed: {item}");
    }
    out
}

pub fn example(report: &ExampleReport) -> String {
    let mut out = example_files(report);
    out.push_str(
        "Next: change it to what your tasks need, then approve it with `narsor-cli catalog \
         approve`. The instance uses nothing of the folder before that.\n",
    );
    out
}

/// What the example wrote.
pub fn example_files(report: &ExampleReport) -> String {
    let mut out = String::new();
    if report.written.is_empty() {
        let _ = writeln!(
            out,
            "Nothing was written: the folder already has {}",
            report.runtime_file
        );
    } else {
        let _ = writeln!(out, "The example is in {}:", report.folder);
        for path in &report.written {
            let _ = writeln!(out, "  written: {path}");
        }
        for path in &report.kept {
            let _ = writeln!(out, "  kept as it was: {path}");
        }
    }
    out
}

/// How an approval ended, and the command for a version that is kept.
pub fn job_result(result: &JobResult) -> String {
    let mut out = job_outcome(result);
    if matches!(result, JobResult::Failed { is_kept: true, .. }) {
        out.push_str(
            " The finished version is kept: `narsor-cli catalog approve` offers to send it again.",
        );
    }
    out
}

/// How an approval ended.
pub fn job_outcome(result: &JobResult) -> String {
    match result {
        JobResult::Approved { version } => format!("Version {} is active.", version.number),
        JobResult::Superseded { version, active } => format!(
            "Version {} was active, and version {} is active now: another computer approved it.",
            version.number, active.number
        ),
        JobResult::Cancelled => "The approval was cancelled. Nothing was sent.".to_string(),
        JobResult::Failed {
            message,
            problems: found,
            ..
        } => {
            let mut out = format!("The approval failed: {message}\n");
            out.push_str(&problems(found));
            out.push_str("The previous version stays active.");
            out
        }
    }
}

/// The note at the creation of a task (R23).
pub fn folder_note(note: &FolderNote) -> String {
    match note {
        FolderNote::NotApproved => "Note: the instance has no approved catalogue, so this task \
             uses nothing of your folder. Approve it with `narsor-cli catalog approve`."
            .to_string(),
        FolderNote::Changed { items } => format!(
            "Note: your folder has changes without an approval ({}). This task uses the \
             approved catalogue. See `narsor-cli catalog diff`.",
            some_items(items)
        ),
    }
}

/// The first of `items`, and how many more there are.
pub fn some_items(items: &[Shown]) -> String {
    let names: Vec<&str> = items.iter().take(3).map(Shown::as_str).collect();
    let more = match items.len() - names.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("{}{more}", names.join(", "))
}

fn sign(change: Change) -> char {
    match change {
        Change::Added => '+',
        Change::Changed => '~',
        Change::Removed => '-',
    }
}

fn change_word(change: Change) -> &'static str {
    match change {
        Change::Added => "new",
        Change::Changed => "changed",
        Change::Removed => "removed",
    }
}

fn sources(sources: &[SourceDifferences], shown_below: &BTreeSet<&Shown>) -> Marked {
    let mut out = Marked::default();
    for source in sources {
        let left_out = if source.is_selected {
            ""
        } else {
            " (left out)"
        };
        let mut head = String::new();
        let _ = writeln!(head, "\n== {}{left_out}", source.label);
        if let Some(commit) = &source.commit {
            let or_none = |commit: &Option<Shown>| match commit {
                Some(commit) => commit.to_string(),
                None => "none".to_string(),
            };
            let (before, after) = (or_none(&commit.before), or_none(&commit.after));
            let _ = writeln!(head, "commit: {before} -> {after}");
        }
        if source.items.is_empty() {
            head.push_str("no change\n");
        }
        out.push_str(&head);
        for item in &source.items {
            out.push_marked(item_text(item, shown_below.contains(&item.item)));
        }
    }
    out
}

fn item_text(item: &ItemDifference, is_shown_below: bool) -> Marked {
    let mut head = format!("{} {}\n", change_word(item.change), item.item);
    for warning in &item.warnings {
        let _ = writeln!(head, "  Warning: {warning}");
    }
    for secret in &item.secrets {
        let or_no = |how: &Option<Shown>| match how {
            Some(how) => how.to_string(),
            None => "not given".to_string(),
        };
        let _ = writeln!(
            head,
            "  secret {}: {} -> {}",
            secret.name,
            or_no(&secret.before),
            or_no(&secret.after)
        );
    }
    let mut out = Marked::plain(head);
    for file in &item.files {
        out.push_marked(file_text(file, is_shown_below));
    }
    out
}

fn file_text(file: &FileDifference, is_shown_below: bool) -> Marked {
    let mut head = format!("  {} {}", change_word(file.change), file.path);
    if file.is_script {
        head.push_str(" (script)");
    }
    match file.becomes_executable {
        Some(true) => head.push_str(" (becomes executable)"),
        Some(false) => head.push_str(" (no longer executable)"),
        None => {}
    }
    head.push('\n');
    if is_shown_below && file.change == Change::Added {
        head.push_str("    the complete text is below, with your consent\n");
        return Marked::plain(head);
    }
    let mut out = Marked::plain(head);
    out.push_marked(with_context(&file.lines()));
    out
}

/// The changed lines with some equal ones around them. What is not shown is
/// counted.
fn with_context(lines: &[ShownLine]) -> Marked {
    let mut shown = vec![false; lines.len()];
    for (at, _) in lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.kind != LineKind::Same)
    {
        let end = (at + CONTEXT + 1).min(lines.len());
        shown[at.saturating_sub(CONTEXT)..end].fill(true);
    }
    let mut out = Marked::default();
    let mut equal = 0;
    let skipped = |out: &mut Marked, equal: &mut usize| {
        if *equal > 0 {
            out.push_line(LineKind::Same, &format!("    … {equal} equal lines"));
            *equal = 0;
        }
    };
    for (line, is_shown) in lines.iter().zip(shown) {
        if !is_shown {
            equal += 1;
            continue;
        }
        skipped(&mut out, &mut equal);
        let sign = match line.kind {
            LineKind::Same => ' ',
            LineKind::Removed => '-',
            LineKind::Added => '+',
        };
        out.push_line(line.kind, &format!("    {sign} {}", line.text));
    }
    skipped(&mut out, &mut equal);
    out
}

/// Every line of `text`.
fn complete(text: &Shown) -> String {
    text.as_str().lines().fold(String::new(), |mut out, line| {
        let _ = writeln!(out, "    | {line}");
        out
    })
}

fn upstream(views: &[UpstreamView]) -> String {
    let mut out = String::new();
    for view in views {
        if view.changes.is_empty() && view.unread.is_empty() {
            continue;
        }
        let state = if view.is_selected {
            ""
        } else if view.is_skipped {
            " (skipped)"
        } else {
            " (left out)"
        };
        let _ = writeln!(out, "\nNew versions for {}{state}:", view.choice);
        for change in &view.changes {
            let _ = writeln!(out, "  {change}");
        }
        for unread in &view.unread {
            let _ = writeln!(out, "  not read: {unread}");
        }
    }
    out
}

/// Each secret that needs a value, and where to store it (R12).
fn secrets(needs: &[SecretNeed]) -> String {
    let mut out = String::new();
    if needs.is_empty() {
        return out;
    }
    out.push_str("\nSecrets that need a value from you:\n");
    for need in needs {
        let items: Vec<&str> = need.items.iter().map(Shown::as_str).collect();
        let state = if need.is_missing {
            "has no value"
        } else {
            "is new; this computer cannot see whether it has a value"
        };
        let _ = writeln!(
            out,
            "  {} for {} ({}) {state}\n    store it: {}",
            need.name,
            need.runtime,
            items.join(", "),
            need.store
        );
    }
    out
}

/// The slots of the set components with the owner's local paths, and the
/// mappings that no slot uses.
fn local_files(proposal: &Proposal) -> String {
    let mut out = String::new();
    if proposal.local_files.is_empty() && proposal.local_file_warnings.is_empty() {
        return out;
    }
    out.push_str("\nLocal files:\n");
    for view in &proposal.local_files {
        let path = view.local_path.as_ref().map_or("no mapping", Shown::as_str);
        let _ = writeln!(
            out,
            "  {} {} -> {}: {path} ({})",
            view.component,
            view.slot,
            view.target,
            view.state.text()
        );
    }
    if !proposal.local_file_warnings.is_empty() {
        out.push_str("\nWarnings of local files:\n");
        for warning in &proposal.local_file_warnings {
            let _ = writeln!(out, "  {warning}");
        }
    }
    out
}

fn unused(proposal: &Proposal) -> String {
    let mut out = String::new();
    if !proposal.unused_components.is_empty() {
        out.push_str("\nComponents that no runtime names, without an effect:\n");
        for name in &proposal.unused_components {
            let _ = writeln!(out, "  {name}");
        }
    }
    out
}

fn problems(problems: &[ProblemView]) -> String {
    let mut out = String::new();
    if !problems.is_empty() {
        out.push_str("\nProblems of the catalogue:\n");
    }
    for problem in problems {
        let item = match &problem.item {
            Some(item) => format!(", {item}"),
            None => String::new(),
        };
        let reason = problem.reason.as_str().replace('\n', "\n    ");
        let _ = writeln!(
            out,
            "  {} ({}{item}): {reason}",
            problem.file, problem.source
        );
    }
    out
}

fn last_check(overview: &Overview) -> String {
    let Some(check) = &overview.last_check else {
        return "\nNever checked for new versions: `narsor-cli catalog check`.\n".to_string();
    };
    let mut out = format!("\nLast check for new versions: {}\n", time(check.at));
    out.push_str(&check_problems(&check.problems));
    out
}

/// One source alone: its configuration, then its state. It names secrets
/// and never holds a value.
pub fn marked_source(view: &SourceView) -> Marked {
    let mut out = Marked::default();
    let _ = writeln!(out, "{} — {}", view.label, view.mark.text());
    match &view.config {
        SourceConfig::Own(own) => {
            let _ = writeln!(out, "Folder:        {}", own.folder);
            let _ = writeln!(out, "Address:       {}", own.address);
        }
        SourceConfig::Set(set) => {
            let _ = writeln!(out, "Repository:    {}", set.repository);
            let git_ref = match &set.git_ref {
                Some(git_ref) => git_ref.to_string(),
                None => "the default branch".to_string(),
            };
            let _ = writeln!(out, "Ref:           {git_ref}");
            let _ = writeln!(out, "Set file:      {}", set.file);
            let names = |names: &[Shown]| match names {
                [] => "none".to_string(),
                names => names
                    .iter()
                    .map(Shown::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            let _ = writeln!(out, "Credentials:   {}", names(&set.credentials));
            let secret = set
                .secret
                .as_ref()
                .map_or("none".to_string(), Shown::to_string);
            let _ = writeln!(out, "Fetch secret:  {secret}");
            for mapping in &set.local_files {
                let _ = writeln!(out, "Local file:    {mapping}");
            }
        }
    }
    if !view.is_registered {
        out.push_str(
            "
This set is no longer in catalog-sets.yaml: an approval of it removes it.
",
        );
    }
    if let Some(commit) = &view.approved_commit {
        let _ = writeln!(
            out,
            "
Approved commit: {commit}"
        );
    }
    let lists: [(&str, &[Shown]); 4] = [
        ("Conflicts", &view.conflicts),
        ("Waits for your consent", &view.consents),
        ("Secrets that need a value", &view.secrets),
        ("Problems", &view.problems),
    ];
    for (heading, list) in lists {
        if list.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{heading}:");
        for entry in list {
            let _ = writeln!(out, "  {}", entry.as_str().replace('\n', "\n    "));
        }
    }
    if view.never_fetched {
        out.push_str("\nNever fetched: check it for new versions first.\n");
    }
    let changes = SourceDifferences {
        choice: view.choice.clone(),
        label: Shown::line("Changes of an approval"),
        is_selected: true,
        commit: view.commit.clone(),
        items: view.items.clone(),
    };
    out.push_marked(sources(std::slice::from_ref(&changes), &BTreeSet::new()));
    match &view.last_check {
        None => out.push_str("\nNever checked for new versions.\n"),
        Some(check) => {
            let _ = writeln!(out, "\nLast check for new versions: {}", time(check.at));
            out.push_str(&check_problems(&check.problems));
        }
    }
    out
}

/// What a check could not do.
pub fn check_problems(problems: &[Shown]) -> String {
    problems.iter().fold(String::new(), |mut out, problem| {
        let problem = problem.as_str().replace('\n', "\n    ");
        let _ = writeln!(out, "  problem: {problem}");
        out
    })
}

fn left_out(overview: &Overview) -> String {
    let mut out = String::new();
    if !overview.left_out.is_empty() {
        out.push_str("\nNot a part of the catalogue:\n");
        for entry in &overview.left_out {
            let _ = writeln!(out, "  {}: {}", entry.path, entry.reason);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: LineKind, text: &str) -> ShownLine {
        ShownLine {
            kind,
            text: Shown::line(text),
        }
    }

    #[test]
    fn marks_exactly_the_removed_and_added_lines_of_a_comparison() {
        let lines = [
            line(LineKind::Same, "- item"),
            line(LineKind::Removed, "old"),
            line(LineKind::Added, "new"),
            line(LineKind::Same, "tail"),
        ];

        let marked = with_context(&lines);

        assert_eq!(
            marked.as_str(),
            "      - item\n    - old\n    + new\n      tail\n"
        );
        assert_eq!(
            marked.kinds(),
            [
                LineKind::Same,
                LineKind::Removed,
                LineKind::Added,
                LineKind::Same
            ]
        );
    }

    #[test]
    fn keeps_the_marks_on_their_lines_when_texts_are_joined() {
        let mut changed = Marked::default();
        changed.push_line(LineKind::Removed, "a");
        changed.push_line(LineKind::Added, "b");
        let mut out = Marked::plain("head\n\nmore\n");
        out.push_marked(changed);
        out.push_str("tail\n");

        assert_eq!(out.as_str(), "head\n\nmore\na\nb\ntail\n");
        assert_eq!(
            out.kinds(),
            [
                LineKind::Same,
                LineKind::Same,
                LineKind::Same,
                LineKind::Removed,
                LineKind::Added,
                LineKind::Same
            ]
        );
    }
}
