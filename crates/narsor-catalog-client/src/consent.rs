//! What the owner agreed to run or to fetch on this computer (KTD7).
//!
//! The order is always show, agree, run. A component is named by the hash of
//! all its files, because a script can read them; a registration by its
//! repository and `ref`. The records are looked up before any script runs and
//! before any git process starts. They do not depend on the differences from
//! the active version: content that came from the server shows no difference,
//! and the owner may never have seen it.

use std::collections::{BTreeMap, BTreeSet};

use narsor_catalog::domain::catalog_set::RegisteredSet;
use narsor_catalog::layout::{place_of, CatalogSource, ItemKind};
use narsor_model::domain::canonical_sha256;
use narsor_shared::catalog_paths::COMPONENT_FILE;
use serde::{Deserialize, Serialize};

use crate::differences::{registration_text, source_label};
use crate::facts::Facts;
use crate::files::{FileEntry, Files};
use crate::local_files::{is_in_slot, slot_targets};
use crate::shown::Shown;

/// The content hash that a consent is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConsentId(pub(crate) String);

impl std::fmt::Display for ConsentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What happens on this computer after the consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentKind {
    /// Its `version` script runs with the rights of the owner, and its
    /// `install` script in an image build.
    RunScripts,
    /// Git connects to the repository with the access of the owner.
    FetchRepository,
}

/// Something that waits for the consent of the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub id: ConsentId,
    pub kind: ConsentKind,
    pub source: Shown,
    /// `component/team/tool`, or the prefix of the set.
    pub item: Shown,
    /// The complete text of everything that the consent covers.
    pub texts: Vec<WaitingText>,
    /// Whether the approval needs it. Otherwise the item stays as it is
    /// approved, and only a check needs it.
    pub blocks_approval: bool,
}

/// One text of a [`Waiting`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitingText {
    pub name: Shown,
    pub text: Shown,
}

/// The id of the registration `set`.
pub(crate) fn registration_id(set: &RegisteredSet) -> ConsentId {
    ConsentId(canonical_sha256(&serde_json::json!({
        "repository": set.url,
        "ref": set.git_ref,
    })))
}

/// The files of the component `name`, by their path below its folder. The
/// owner's local files in its slots are not among them: they are no script,
/// and each change of them would ask for the consent again.
fn component_files(files: &Files, name: &str) -> BTreeMap<String, FileEntry> {
    let mut found: BTreeMap<String, FileEntry> = files
        .iter()
        .filter_map(|(path, file)| {
            let item = place_of(path).ok()?.item?;
            if item.kind != ItemKind::Component || item.name != name {
                return None;
            }
            // `runtime/components/<name>/…` or `sets/<prefix>/components/<name>/…`
            let depth = match CatalogSource::of(path) {
                CatalogSource::Own => 3,
                CatalogSource::Set(_) => 4,
            };
            let below = path.split('/').skip(depth).collect::<Vec<_>>().join("/");
            Some((below, file.clone()))
        })
        .collect();
    let targets = found
        .get(COMPONENT_FILE)
        .map(slot_targets)
        .unwrap_or_default();
    found.retain(|path, _| !is_in_slot(path, &targets));
    found
}

/// The id of the complete content of the component `name`.
pub(crate) fn component_id(files: &Files, name: &str) -> ConsentId {
    let content: BTreeMap<String, serde_json::Value> = component_files(files, name)
        .into_iter()
        .map(|(path, file)| {
            let value = serde_json::json!([file.sha256(), file.executable]);
            (path, value)
        })
        .collect();
    ConsentId(canonical_sha256(
        &serde_json::json!({ "component": content }),
    ))
}

/// The components of the runtimes that have a script for this computer, with
/// their ids.
pub(crate) fn components_with_scripts(files: &Files, facts: &Facts) -> BTreeMap<String, ConsentId> {
    facts
        .runtimes
        .values()
        .flat_map(|runtime| &runtime.image.components)
        .filter(|component| component.install.is_some() || component.version.is_some())
        .map(|component| {
            let name = component.name.clone();
            let id = component_id(files, &name);
            (name, id)
        })
        .collect()
}

/// The components of `files` in `ids` that have no consent. `needed` are the
/// ones whose scripts the approval runs.
pub(crate) fn waiting_components(
    files: &Files,
    ids: &BTreeMap<String, ConsentId>,
    agreed: &BTreeSet<String>,
    needed: &BTreeSet<String>,
) -> Vec<Waiting> {
    ids.iter()
        .filter(|(_, id)| !agreed.contains(&id.0))
        .map(|(name, id)| {
            let source = match name.split_once('/') {
                Some((prefix, _)) => CatalogSource::Set(prefix.to_string()),
                None => CatalogSource::Own,
            };
            Waiting {
                id: id.clone(),
                kind: ConsentKind::RunScripts,
                source: source_label(&source),
                item: Shown::line(format!("{}/{name}", ItemKind::Component.noun())),
                texts: component_files(files, name)
                    .into_iter()
                    .map(|(path, file)| WaitingText {
                        name: Shown::line(path),
                        text: Shown::bytes(&file.bytes.0),
                    })
                    .collect(),
                blocks_approval: needed.contains(name),
            }
        })
        .collect()
}

/// The registrations of `sets` that have no consent.
pub(crate) fn waiting_registrations<'a>(
    sets: impl Iterator<Item = &'a RegisteredSet>,
    agreed: &BTreeSet<String>,
) -> Vec<Waiting> {
    sets.map(|set| (set, registration_id(set)))
        .filter(|(_, id)| !agreed.contains(&id.0))
        .map(|(set, id)| Waiting {
            id,
            kind: ConsentKind::FetchRepository,
            source: source_label(&CatalogSource::Set(set.prefix.clone())),
            item: Shown::line(&set.prefix),
            texts: vec![WaitingText {
                name: Shown::line("registration"),
                text: registration_text(set),
            }],
            blocks_approval: false,
        })
        .collect()
}
