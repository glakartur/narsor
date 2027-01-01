//! The catalogue that an approval makes: the chosen sources as they are now,
//! and the approved version of each source that is left out (S1).
//!
//! A catalog set and its registration are one source. The registration is in
//! a file of the owner, so leaving out a set keeps its approved registration,
//! and leaving out the own folder still takes the registrations of the chosen
//! sets. Only the staged copy of the file is composed; the file of the owner,
//! with its comments, is not touched.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use narsor_catalog::domain::catalog_set::{RegisteredSet, Registrations};
use narsor_catalog::layout::CatalogSource;
use narsor_catalog::sets::store::SET_META_FILE;
use narsor_catalog::sets::{ReadRegistrations, SetMeta};
use narsor_shared::qualified_name::set_prefix_problem;

use crate::choice::{Choice, Selection};
use crate::files::{of_source, set_dir, FileEntry, Files};
use crate::folder::REGISTRATIONS;
use crate::local_files::strip;

/// A copy of a set that this computer fetched.
#[derive(Clone)]
pub(crate) struct FetchedSet {
    /// The registration it was fetched for.
    pub registration: RegisteredSet,
    pub files: Files,
}

/// The parts a catalogue is composed of.
pub(crate) struct Parts<'a> {
    /// The files of the owner's folder.
    pub folder: &'a Files,
    /// The files of the active version; empty without one.
    pub active: &'a Files,
    pub fetched: &'a BTreeMap<String, FetchedSet>,
}

pub(crate) struct Composed {
    pub files: Files,
    /// The chosen sets that have no copy yet.
    pub never_fetched: Vec<String>,
}

/// The registrations in `files`, by prefix in file order.
pub(crate) fn registrations(files: &Files) -> ReadRegistrations {
    match files.get(REGISTRATIONS) {
        Some(file) => ReadRegistrations::parse(&String::from_utf8_lossy(&file.bytes.0)),
        None => ReadRegistrations::default(),
    }
}

/// The registered sets of `read`, by prefix.
pub(crate) fn sets_of(read: ReadRegistrations) -> BTreeMap<String, RegisteredSet> {
    read.entries
        .into_iter()
        .map(|entry| (entry.set.prefix.clone(), entry.set))
        .collect()
}

/// Every set that the folder or the active version registers. A prefix that is
/// not valid is a problem of the file, not a source.
pub(crate) fn set_prefixes(parts: &Parts<'_>) -> BTreeSet<String> {
    [parts.folder, parts.active]
        .into_iter()
        .flat_map(|files| registrations(files).entries)
        .map(|entry| entry.set.prefix)
        .filter(|prefix| set_prefix_problem(prefix).is_none())
        .collect()
}

pub(crate) fn compose(parts: &Parts<'_>, selection: &Selection, now: DateTime<Utc>) -> Composed {
    let takes_own = selection.includes(&Choice::Own);
    let own = if takes_own {
        parts.folder
    } else {
        parts.active
    };
    let mut files: Files = of_source(own, &CatalogSource::Own)
        .filter(|(path, _)| *path != REGISTRATIONS)
        .map(|(path, file)| (path.clone(), file.clone()))
        .collect();
    let mut never_fetched = Vec::new();

    let mine = registrations(parts.folder);
    let approved = registrations(parts.active);
    if mine.has_problems() {
        // As it is: the validation names every problem of the file.
        copy(parts.folder, REGISTRATIONS, &mut files);
        return Composed {
            files,
            never_fetched,
        };
    }
    let sets = |read: &ReadRegistrations| -> Vec<RegisteredSet> {
        read.entries.iter().map(|entry| entry.set.clone()).collect()
    };
    let (mine, approved) = (sets(&mine), sets(&approved));
    let find = |sets: &[RegisteredSet], prefix: &str| -> Option<RegisteredSet> {
        sets.iter().find(|set| set.prefix == prefix).cloned()
    };
    let mut registered = Vec::new();
    let mut seen = BTreeSet::new();
    for set in mine.iter().chain(&approved) {
        let prefix = &set.prefix;
        if !seen.insert(prefix.clone()) {
            continue;
        }
        let old = find(&approved, prefix);
        if !selection.includes(&Choice::Set(prefix.clone())) {
            if let Some(old) = old {
                registered.push(old);
                copy_set(parts.active, prefix, &mut files);
            }
            continue;
        }
        // No longer registered: the set goes away with its copy.
        let Some(new) = find(&mine, prefix) else {
            continue;
        };
        let approved_copy = old
            .filter(|old| has_same_origin(old, &new))
            .map(|_| {
                // What the owner's disk holds now goes in after the compose.
                let mut copy = set_files(parts.active, prefix);
                strip(&mut copy, prefix);
                copy
            })
            .filter(|copy| !copy.is_empty());
        let fetched_copy = parts
            .fetched
            .get(prefix)
            .filter(|copy| has_same_origin(&copy.registration, &new))
            .map(|copy| copy.files.clone());
        match newest(prefix, approved_copy, fetched_copy, now) {
            Some(copy) => files.extend(copy),
            None => never_fetched.push(prefix.clone()),
        }
        registered.push(new);
    }
    write_registrations(parts, takes_own, registered, (&mine, &approved), &mut files);
    Composed {
        files,
        never_fetched,
    }
}

/// Whether two registrations fetch the same.
pub(crate) fn has_same_origin(a: &RegisteredSet, b: &RegisteredSet) -> bool {
    (&a.url, &a.git_ref, &a.file) == (&b.url, &b.git_ref, &b.file)
}

fn set_files(files: &Files, prefix: &str) -> Files {
    of_source(files, &CatalogSource::Set(prefix.to_string()))
        .map(|(path, file)| (path.clone(), file.clone()))
        .collect()
}

fn copy_set(from: &Files, prefix: &str, into: &mut Files) {
    into.extend(set_files(from, prefix));
}

fn copy(from: &Files, path: &str, into: &mut Files) {
    if let Some(file) = from.get(path) {
        into.insert(path.to_string(), file.clone());
    }
}

/// The copy that was fetched last. The approved one can be newer: another
/// computer fetched it. A copy that differs only in the time of its fetch is
/// the approved one, so that a fetch without news is no difference.
fn newest(
    prefix: &str,
    approved: Option<Files>,
    fetched: Option<Files>,
    now: DateTime<Utc>,
) -> Option<Files> {
    let (approved, fetched) = match (approved, fetched) {
        (Some(approved), Some(fetched)) => (approved, fetched),
        (approved, fetched) => return approved.or(fetched),
    };
    let meta_path = format!("{}/{SET_META_FILE}", set_dir(prefix));
    let meta = |files: &Files| -> Option<SetMeta> {
        serde_json::from_slice(&files.get(&meta_path)?.bytes.0).ok()
    };
    let (Some(old), Some(new)) = (meta(&approved), meta(&fetched)) else {
        return Some(fetched);
    };
    let without_meta = |files: &Files| -> Files {
        let mut files = files.clone();
        files.remove(&meta_path);
        files
    };
    let is_same_commit = SetMeta {
        fetched_at: old.fetched_at,
        ..new.clone()
    } == old
        && without_meta(&approved) == without_meta(&fetched);
    // A time in the future is a wrong clock, not a newer copy.
    let approved_is_newer = old.fetched_at > new.fetched_at && old.fetched_at <= now;
    Some(if is_same_commit || approved_is_newer {
        approved
    } else {
        fetched
    })
}

/// Puts the registration file for `registered` into `files`: the text of the
/// owner or of the active version when it says the same, else a new one.
fn write_registrations(
    parts: &Parts<'_>,
    takes_own: bool,
    registered: Vec<RegisteredSet>,
    (mine, approved): (&[RegisteredSet], &[RegisteredSet]),
    files: &mut Files,
) {
    let mut texts = [(parts.folder, mine), (parts.active, approved)];
    if !takes_own {
        texts.reverse();
    }
    let same = texts
        .iter()
        .find(|(from, sets)| *sets == registered.as_slice() && from.contains_key(REGISTRATIONS));
    if let Some((from, _)) = same {
        copy(from, REGISTRATIONS, files);
    } else if !registered.is_empty() {
        let text = serde_yaml::to_string(&Registrations { sets: registered })
            .expect("registrations are always YAML");
        files.insert(
            REGISTRATIONS.to_string(),
            FileEntry::new(text.into_bytes(), false),
        );
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    fn copy_of(commit: &str, fetched_at: DateTime<Utc>) -> Files {
        let meta = SetMeta {
            name: "Team tools".to_string(),
            description: None,
            url: "https://git.example.com/team.git".to_string(),
            git_ref: None,
            commit: commit.to_string(),
            fetched_at,
            egress: Vec::new(),
        };
        let path = format!("{}/{SET_META_FILE}", set_dir("team"));
        let file = FileEntry::new(serde_json::to_vec(&meta).unwrap(), false);
        [(path, file)].into()
    }

    #[test]
    fn the_copy_of_a_set_that_was_fetched_last_is_taken_unless_its_time_is_in_the_future() {
        let now = Utc::now();
        // The minutes from now to the fetch of each copy.
        for (case, approved, fetched, takes_approved) in [
            ("another computer fetched later", -1, -2, true),
            ("this computer fetched later", -2, -1, false),
            ("the other computer has a wrong clock", 1, -1, false),
        ] {
            let approved = copy_of("a", now + TimeDelta::minutes(approved));
            let fetched = copy_of("b", now + TimeDelta::minutes(fetched));
            let expected = if takes_approved { &approved } else { &fetched }.clone();

            let taken = newest("team", Some(approved), Some(fetched), now);

            assert!(taken == Some(expected), "{case}");
        }
    }

    fn registered(prefix: &str, url: &str) -> RegisteredSet {
        RegisteredSet {
            prefix: prefix.to_string(),
            url: url.to_string(),
            git_ref: None,
            file: "narsor-set.yaml".to_string(),
            secret: None,
            credentials: Vec::new(),
            local_files: Default::default(),
        }
    }

    fn registration_file(sets: Vec<RegisteredSet>) -> Files {
        let text = serde_yaml::to_string(&Registrations { sets }).unwrap();
        [(
            REGISTRATIONS.to_string(),
            FileEntry::new(text.into_bytes(), false),
        )]
        .into()
    }

    #[test]
    fn a_merged_registration_file_is_written_in_map_form() {
        let folder = registration_file(vec![
            registered("zeta", "https://git.example.com/new.git"),
            registered("alpha", "https://git.example.com/alpha.git"),
        ]);
        let active = registration_file(vec![registered("zeta", "https://git.example.com/old.git")]);
        let fetched = BTreeMap::new();
        let parts = Parts {
            folder: &folder,
            active: &active,
            fetched: &fetched,
        };
        let selection = Selection::without([Choice::Set("zeta".to_string())]);

        let composed = compose(&parts, &selection, Utc::now());

        let text = String::from_utf8(composed.files[REGISTRATIONS].bytes.0.to_vec()).unwrap();
        assert!(!text.contains("prefix"), "{text}");
        let read = Registrations::parse(&text).expect("the written file parses");
        assert_eq!(
            read.sets,
            [
                registered("zeta", "https://git.example.com/old.git"),
                registered("alpha", "https://git.example.com/alpha.git"),
            ]
        );
    }
}
