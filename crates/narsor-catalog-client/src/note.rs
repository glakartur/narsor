//! Whether the folder has changes without an approval (R23): a cheap look at
//! the files, without the composed catalogue and its validation.

use std::collections::{BTreeMap, BTreeSet};

use narsor_catalog::layout::CatalogSource;
use narsor_protocol::controller::CatalogueStatusResponse;
use serde::Serialize;

use crate::facts::item_of;
use crate::files::{of_source, Files};
use crate::folder::Collected;
use crate::shown::Shown;
use crate::state::Base;

/// What the owner must know about the folder when a task is created: the task
/// uses the approved catalogue, not the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FolderNote {
    /// The instance has no approved catalogue, and the folder has files for
    /// one.
    NotApproved,
    /// These own items changed and have no approval.
    Changed { items: Vec<Shown> },
}

/// A file as it is compared: its hash and whether it may be executed.
type Marks = BTreeMap<String, (String, bool)>;

/// Compares the folder with its base, so that a newer version of another
/// computer is no change here; without a usable base with the active version.
pub(crate) fn folder_note(
    status: &CatalogueStatusResponse,
    base: Option<&Base>,
    folder: &Collected,
) -> Option<FolderNote> {
    let has_items = !(folder.files.is_empty() && folder.problems.is_empty());
    let Some(active) = &status.active else {
        return has_items.then_some(FolderNote::NotApproved);
    };
    let base = base.filter(|base| status.history.iter().any(|record| record.id == base.id));
    let before: Marks = match base {
        Some(base) => marks(&base.files),
        None => active
            .content
            .files
            .iter()
            .filter(|(path, _)| CatalogSource::of(path) == CatalogSource::Own)
            .map(|(path, file)| (path.clone(), (file.sha256.clone(), file.executable)))
            .collect(),
    };
    let after = marks(&folder.files);
    let mut items: BTreeSet<String> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .map(|path| item_of(path).key)
        .collect();
    items.extend(
        folder
            .problems
            .iter()
            .map(|problem| item_of(&problem.file).key),
    );
    (!items.is_empty()).then(|| FolderNote::Changed {
        items: items.iter().map(Shown::line).collect(),
    })
}

fn marks(files: &Files) -> Marks {
    of_source(files, &CatalogSource::Own)
        .map(|(path, file)| (path.clone(), (file.sha256(), file.executable)))
        .collect()
}
