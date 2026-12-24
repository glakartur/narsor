//! Bringing the changes of the active version into the folder (F3, R13).
//!
//! The comparison has three sides for each own item: the base (the version
//! the folder was last in step with), the folder and the active version. An
//! item that only the other side changed is taken. An item that both changed
//! is a conflict, which changes no file: the owner edits their own one and
//! closes the conflict (S2).

use std::collections::{BTreeMap, BTreeSet};

use narsor_catalog::domain::catalog_set::RegisteredSet;
use narsor_catalog::layout::CatalogSource;

use crate::compose::registrations;
use crate::facts::item_of;
use crate::files::{of_source, Files};
use crate::folder::{Change, REGISTRATIONS};

/// What a merge does.
pub(crate) struct Plan {
    /// The changes of the folder, all of them of items without a conflict.
    pub changes: Vec<Change>,
    /// The keys of the items that both sides changed.
    pub conflicts: BTreeSet<String>,
}

/// The own files of a catalogue, with the registrations, by item.
pub(crate) fn own_items(files: &Files) -> BTreeMap<String, Files> {
    let mut items: BTreeMap<String, Files> = BTreeMap::new();
    for (path, file) in of_source(files, &CatalogSource::Own) {
        items
            .entry(item_of(path).key)
            .or_default()
            .insert(path.clone(), file.clone());
    }
    items
}

pub(crate) fn plan(base: &Files, folder: &Files, other: &Files) -> Plan {
    let (base, folder, other) = (own_items(base), own_items(folder), own_items(other));
    let keys: BTreeSet<&String> = base
        .keys()
        .chain(folder.keys())
        .chain(other.keys())
        .collect();
    let none = Files::new();
    let mut plan = Plan {
        changes: Vec::new(),
        conflicts: BTreeSet::new(),
    };
    for key in keys {
        let old = base.get(key).unwrap_or(&none);
        let mine = folder.get(key).unwrap_or(&none);
        let theirs = other.get(key).unwrap_or(&none);
        if says_the_same(key, old, theirs) || says_the_same(key, mine, theirs) {
            continue;
        }
        if mine != old {
            plan.conflicts.insert(key.clone());
            continue;
        }
        let paths: BTreeSet<&String> = mine.keys().chain(theirs.keys()).collect();
        plan.changes.extend(
            paths
                .into_iter()
                .filter(|path| mine.get(*path) != theirs.get(*path))
                .map(|path| Change {
                    path: path.clone(),
                    before: mine.get(path).cloned(),
                    after: theirs.get(path).cloned(),
                }),
        );
    }
    plan
}

/// Whether two versions of the item `key` mean the same. A comment in the
/// registration file is the owner's own matter: it is no reason to replace
/// the file or to ask.
fn says_the_same(key: &str, a: &Files, b: &Files) -> bool {
    a == b
        || (key == REGISTRATIONS && {
            let entries = |files: &Files| -> Option<BTreeMap<String, RegisteredSet>> {
                let read = registrations(files);
                (!read.has_problems()).then(|| {
                    read.entries
                        .into_iter()
                        .map(|entry| (entry.set.prefix.clone(), entry.set))
                        .collect()
                })
            };
            entries(a).is_some_and(|a| Some(a) == entries(b))
        })
}

/// The base after a merge: the version `other`, but the old base for each item
/// of `open`, so that a later merge still sees what both sides changed.
pub(crate) fn merged_base(base: &Files, other: &Files, open: &BTreeSet<String>) -> Files {
    let (mut old, mut new) = (own_items(base), own_items(other));
    for key in open {
        new.remove(key);
        if let Some(files) = old.remove(key) {
            new.insert(key.clone(), files);
        }
    }
    new.into_values().flatten().collect()
}
