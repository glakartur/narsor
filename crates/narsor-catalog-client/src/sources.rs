//! Each source of the catalogue alone: its configuration, and its state
//! whatever the owner's selection takes.
//!
//! The state comes from a draft that takes every source and no new version
//! of a runtime, so a source that the owner leaves out still shows its
//! changes. The mark is computed here once, for every client.

use std::collections::BTreeSet;

use narsor_catalog::domain::catalog_set::RegisteredSet;
use narsor_catalog::layout::CatalogSource;
use narsor_shared::git::repository_address;
use narsor_shared::qualified_name::set_prefix_problem;

use crate::choice::Choice;
use crate::compose::registrations;
use crate::consent::ConsentKind;
use crate::differences::{set_commit, source_label};
use crate::draft::{Draft, Situation};
use crate::files::Files;
use crate::overview::{
    Conflict, LastCheckView, OwnConfig, ProblemView, SetConfig, SourceConfig, SourceMark,
    SourceView,
};
use crate::shown::Shown;

/// How the list names the own catalogue.
const LOCAL: &str = "local";

/// One row before its state is known.
struct Row {
    choice: Choice,
    /// The registration that configures a set: the folder's, or without one
    /// the approved one.
    registration: Option<RegisteredSet>,
    /// The problems of its entry in `catalog-sets.yaml`.
    registration_problems: Vec<String>,
    is_registered: bool,
}

/// The rows of the Sets list with their state. `all` is the draft of every
/// source without new versions; `None` without a folder.
pub(crate) fn source_views(
    situation: &Situation,
    own: OwnConfig,
    conflicts: &[Conflict],
    all: Option<&Draft>,
    last_check: impl Fn(Option<&str>) -> Option<LastCheckView>,
) -> Vec<SourceView> {
    let active = situation.active_files();
    // With a problem in catalog-sets.yaml the draft has no set, so it shows
    // nothing about the state of one.
    let sets_unknown = (situation.folder.as_ref())
        .is_some_and(|folder| registrations(&folder.files).has_problems());
    rows(
        situation.folder.as_ref().map(|folder| &folder.files),
        &active,
    )
    .into_iter()
    .map(|row| {
        let prefix = match &row.choice {
            Choice::Set(prefix) => Some(prefix.as_str()),
            _ => None,
        };
        let all = all.filter(|_| prefix.is_none() || !sets_unknown);
        let source = match prefix {
            Some(prefix) => CatalogSource::Set(prefix.to_string()),
            None => CatalogSource::Own,
        };
        let label = source_label(&source);
        let proposal = all.map(|draft| &draft.proposal);
        let differences = proposal.and_then(|proposal| {
            let sources = proposal.sources.iter();
            sources.clone().find(|found| found.choice == row.choice)
        });
        let conflicts: Vec<Shown> = match prefix {
            // Every conflict is one of a file of the owner's folder.
            None => conflicts
                .iter()
                .map(|conflict| conflict.item.clone())
                .collect(),
            Some(_) => Vec::new(),
        };
        let secrets = proposal
            .into_iter()
            .flat_map(|proposal| &proposal.secrets)
            .filter(|need| need.sources.contains(&row.choice))
            .map(|need| need.name.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let consents = proposal
            .into_iter()
            .flat_map(|proposal| &proposal.waiting)
            .filter(|waiting| waiting.source == label)
            .map(|waiting| match waiting.kind {
                ConsentKind::FetchRepository => {
                    Shown::line("its repository waits for your consent to be fetched")
                }
                ConsentKind::RunScripts => Shown::line(format!(
                    "the scripts of {} wait for your consent to run on this computer",
                    waiting.item
                )),
            })
            .collect();
        let mut problems: Vec<Shown> = row
            .registration_problems
            .iter()
            .map(|problem| Shown::line(format!("catalog-sets.yaml: {problem}")))
            .collect();
        if prefix.is_some() && sets_unknown && problems.is_empty() {
            problems.push(Shown::line(
                "catalog-sets.yaml has problems: correct them to see the state of this set",
            ));
        }
        problems.extend(
            proposal
                .into_iter()
                .flat_map(|proposal| &proposal.problems)
                .filter(|problem| problem.source == label)
                .map(problem_text),
        );
        let never_fetched = prefix.is_some_and(|prefix| {
            all.is_some_and(|draft| draft.never_fetched.iter().any(|it| it == prefix))
        });
        let mut view = SourceView {
            label: Shown::line(prefix.unwrap_or(LOCAL)),
            mark: SourceMark::UpToDate,
            config: match &row.registration {
                Some(set) => SourceConfig::Set(set_config(set)),
                None => SourceConfig::Own(own.clone()),
            },
            is_registered: row.is_registered,
            approved_commit: prefix.and_then(|prefix| set_commit(&active, prefix)),
            commit: differences.and_then(|found| found.commit.clone()),
            items: differences
                .map(|found| found.items.clone())
                .unwrap_or_default(),
            conflicts,
            secrets,
            consents,
            problems,
            never_fetched,
            last_check: last_check(prefix),
            choice: row.choice,
        };
        view.mark = mark(&view);
        view
    })
    .collect()
}

/// The own catalogue, the sets of the folder in file order, then the sets
/// that only the active version registers.
fn rows(folder: Option<&Files>, active: &Files) -> Vec<Row> {
    let mut rows = vec![Row {
        choice: Choice::Own,
        registration: None,
        registration_problems: Vec::new(),
        is_registered: true,
    }];
    let mut seen = BTreeSet::new();
    let mine = folder.map(registrations).unwrap_or_default();
    // A missing folder or a file that cannot be read does not say that a set
    // left it.
    let says_nothing = folder.is_none() || mine.is_unreadable();
    for entry in mine.entries {
        let prefix = entry.set.prefix.clone();
        if set_prefix_problem(&prefix).is_some() || !seen.insert(prefix.clone()) {
            continue;
        }
        rows.push(Row {
            choice: Choice::Set(prefix),
            registration_problems: entry.problems,
            registration: Some(entry.set),
            is_registered: true,
        });
    }
    for entry in registrations(active).entries {
        let prefix = entry.set.prefix.clone();
        if set_prefix_problem(&prefix).is_some() || !seen.insert(prefix.clone()) {
            continue;
        }
        rows.push(Row {
            choice: Choice::Set(prefix),
            registration: Some(entry.set),
            registration_problems: Vec::new(),
            is_registered: says_nothing,
        });
    }
    rows
}

fn set_config(set: &RegisteredSet) -> SetConfig {
    SetConfig {
        repository: Shown::line(repository_address(&set.url)),
        git_ref: set.git_ref.as_ref().map(Shown::line),
        file: Shown::line(&set.file),
        credentials: set.credentials.iter().map(Shown::line).collect(),
        secret: set.secret.as_ref().map(Shown::line),
        local_files: set
            .local_files
            .iter()
            .flat_map(|(component, slots)| {
                slots
                    .iter()
                    .map(move |(slot, path)| Shown::line(format!("{component}.{slot}: {path}")))
            })
            .collect(),
    }
}

fn problem_text(problem: &ProblemView) -> Shown {
    let place = match &problem.item {
        Some(item) => format!("{} ({item})", problem.file),
        None => problem.file.to_string(),
    };
    Shown::text(format!("{place}: {}", problem.reason))
}

/// The first state that applies, in the order of [`SourceMark`].
fn mark(view: &SourceView) -> SourceMark {
    let check_failed = view
        .last_check
        .as_ref()
        .is_some_and(|check| !check.problems.is_empty());
    if !view.conflicts.is_empty() {
        SourceMark::Conflict
    } else if !view.consents.is_empty()
        || !view.secrets.is_empty()
        || !view.problems.is_empty()
        || view.never_fetched
        || check_failed
    {
        SourceMark::NeedsAttention
    } else if view.commit.is_some() || !view.items.is_empty() {
        SourceMark::NewVersion
    } else {
        SourceMark::UpToDate
    }
}
