//! What an approval changes, by source (R5).
//!
//! Every file is here with its complete text before and after, so that a
//! client can show a script as it is or as a line comparison. All texts are
//! [`Shown`].

use std::collections::{BTreeMap, BTreeSet};

use narsor_catalog::layout::{place_of, CatalogSource, ItemKind};
use narsor_catalog::sets::store::SET_META_FILE;
use narsor_catalog::sets::SetMeta;
use narsor_model::domain::catalog_set::RegisteredSet;
use narsor_shared::git::repository_address;
use serde::Serialize;

use crate::choice::{Choice, Selection};
use crate::compose::{registrations, sets_of};
use crate::facts::{item_of, Facts, ItemRef, Secrets, REGISTRATION_KEY};
use crate::files::{set_dir, FileEntry, Files};
use crate::folder::REGISTRATIONS;
use crate::shown::Shown;

/// What happens to an item, a file or a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Added,
    Changed,
    Removed,
}

impl Change {
    fn between<T: PartialEq>(before: Option<&T>, after: Option<&T>) -> Option<Self> {
        match (before, after) {
            (None, Some(_)) => Some(Self::Added),
            (Some(_), None) => Some(Self::Removed),
            (Some(before), Some(after)) if before != after => Some(Self::Changed),
            _ => None,
        }
    }
}

/// One source and what it changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceDifferences {
    pub choice: Choice,
    pub label: Shown,
    /// Whether the approval takes this source.
    pub is_selected: bool,
    /// The repository and commit of a set, before and after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitChange>,
    /// The items that change. Empty: the source stays as it is approved.
    pub items: Vec<ItemDifference>,
}

/// The version of a set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitChange {
    pub before: Option<Shown>,
    pub after: Option<Shown>,
}

/// One item that changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemDifference {
    /// `workflow/build`, `component/team/tool`, `registration`…
    pub item: Shown,
    pub change: Change,
    pub files: Vec<FileDifference>,
    /// Each secret that the item gets, loses, or gets in another way.
    pub secrets: Vec<SecretDifference>,
    /// What the owner must know about the change.
    pub warnings: Vec<Shown>,
}

/// One file that changes. Its JSON has the [`lines`](Self::lines) in place of
/// the two texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDifference {
    pub path: Shown,
    pub change: Change,
    /// Whether it is a script that Narsor runs.
    pub is_script: bool,
    /// The complete text.
    pub before: Option<Shown>,
    pub after: Option<Shown>,
    /// Whether the file may be executed, when that changes.
    pub becomes_executable: Option<bool>,
}

/// One secret of an item. It has a name and never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretDifference {
    pub name: Shown,
    pub change: Change,
    /// How the item gets it.
    pub before: Option<Shown>,
    pub after: Option<Shown>,
}

/// One catalogue of a comparison.
#[derive(Clone, Copy)]
pub(crate) struct Side<'a> {
    pub files: &'a Files,
    pub facts: &'a Facts,
}

/// A source as a person reads it.
pub(crate) fn source_label(source: &CatalogSource) -> Shown {
    Shown::line(source.to_string())
}

/// Compares two catalogues, source by source: the own folder first. A source
/// of `prefixes` is there also without a change, so that it can be chosen.
pub(crate) fn compare(
    before: Side<'_>,
    after: Side<'_>,
    prefixes: &BTreeSet<String>,
    selection: &Selection,
    scripts_run_in_containers: bool,
) -> Vec<SourceDifferences> {
    let (old_read, new_read) = (registrations(before.files), registrations(after.files));
    let has_problems = old_read.has_problems() || new_read.has_problems();
    let (old_sets, new_sets) = (sets_of(old_read), sets_of(new_read));
    // The registration file itself is a difference when its entries say the
    // same and the text does not, or when nobody can read them. Otherwise each
    // changed entry is with its set.
    let shows_registration_file = has_problems || old_sets == new_sets;

    let mut items: BTreeMap<ItemRef, Vec<FileDifference>> = BTreeMap::new();
    let paths: BTreeSet<&String> = before.files.keys().chain(after.files.keys()).collect();
    for path in paths {
        if path == REGISTRATIONS && !shows_registration_file {
            continue;
        }
        let (old, new) = (before.files.get(path), after.files.get(path));
        if let Some(difference) = file_difference(path, old, new) {
            items.entry(item_of(path)).or_default().push(difference);
        }
    }
    for prefix in prefixes {
        let (old, new) = (old_sets.get(prefix), new_sets.get(prefix));
        if let Some(change) = Change::between(old, new) {
            let difference = FileDifference {
                path: Shown::line(format!("{REGISTRATIONS} ({prefix})")),
                change,
                is_script: false,
                before: old.map(registration_text),
                after: new.map(registration_text),
                becomes_executable: None,
            };
            let holder = ItemRef {
                source: CatalogSource::Set(prefix.clone()),
                key: REGISTRATION_KEY.to_string(),
            };
            items.entry(holder).or_default().push(difference);
        }
    }
    // A runtime gets a secret when one of its components does, also when its
    // own file stays the same.
    let holders = before
        .facts
        .secrets
        .keys()
        .chain(after.facts.secrets.keys());
    for holder in holders {
        if !secret_differences(before.facts, after.facts, holder).is_empty() {
            items.entry(holder.clone()).or_default();
        }
    }

    let mut sources: BTreeMap<CatalogSource, Vec<ItemDifference>> = BTreeMap::new();
    sources.insert(CatalogSource::Own, Vec::new());
    for prefix in prefixes {
        sources.insert(CatalogSource::Set(prefix.clone()), Vec::new());
    }
    let old_items = items_of(before.files, &old_sets);
    let new_items = items_of(after.files, &new_sets);
    for (item, files) in items {
        let change = match (old_items.contains(&item), new_items.contains(&item)) {
            (false, _) => Change::Added,
            (_, false) => Change::Removed,
            _ => Change::Changed,
        };
        let difference = ItemDifference {
            change,
            secrets: secret_differences(before.facts, after.facts, &item),
            warnings: warnings(before.facts, after.facts, &item, scripts_run_in_containers),
            files,
            item: Shown::line(&item.key),
        };
        sources.entry(item.source).or_default().push(difference);
    }
    sources
        .into_iter()
        .map(|(source, items)| {
            let choice = match &source {
                CatalogSource::Own => Choice::Own,
                CatalogSource::Set(prefix) => Choice::Set(prefix.clone()),
            };
            SourceDifferences {
                is_selected: selection.includes(&choice),
                label: source_label(&source),
                commit: commit_change(before.files, after.files, &source),
                choice,
                items,
            }
        })
        .collect()
}

/// Every item of a catalogue with these `files` and registered `sets`.
fn items_of(files: &Files, sets: &BTreeMap<String, RegisteredSet>) -> BTreeSet<ItemRef> {
    let registered = sets.keys().map(|prefix| ItemRef {
        source: CatalogSource::Set(prefix.clone()),
        key: REGISTRATION_KEY.to_string(),
    });
    files
        .keys()
        .map(|path| item_of(path))
        .chain(registered)
        .collect()
}

/// A registration with every field that says something. The repository has
/// its real host and complete path: the owner agrees to a connection to it.
pub(crate) fn registration_text(set: &RegisteredSet) -> Shown {
    let address = repository_address(&set.url);
    let mut lines = vec![format!("repository: {address}")];
    if address != set.url {
        lines.push("the address also has a user name or a password, not shown here".to_string());
    }
    let git_ref = set.git_ref.as_deref().unwrap_or("(default branch)");
    lines.push(format!("ref: {git_ref}"));
    lines.push(format!("file: {}", set.file));
    if let Some(secret) = &set.secret {
        lines.push(format!("secret that no part of the set may use: {secret}"));
    }
    if !set.credentials.is_empty() {
        lines.push(format!("task secrets: {}", set.credentials.join(", ")));
    }
    for (component, slots) in &set.local_files {
        for (slot, path) in slots {
            lines.push(format!("local file {component}.{slot}: {path}"));
        }
    }
    // Each value on its own line, also one that holds a line break.
    let lines: Vec<String> = lines
        .iter()
        .map(|line| Shown::line(line).to_string())
        .collect();
    Shown::text(lines.join("\n"))
}

fn file_difference(
    path: &str,
    before: Option<&FileEntry>,
    after: Option<&FileEntry>,
) -> Option<FileDifference> {
    let change = Change::between(before, after)?;
    let is_executable = |file: Option<&FileEntry>| file.is_some_and(|file| file.executable);
    let (old_mode, new_mode) = (is_executable(before), is_executable(after));
    Some(FileDifference {
        path: Shown::line(path),
        change,
        is_script: is_script(path),
        before: before.map(|file| Shown::bytes(&file.bytes.0)),
        after: after.map(|file| Shown::bytes(&file.bytes.0)),
        becomes_executable: (after.is_some() && old_mode != new_mode).then_some(new_mode),
    })
}

/// Whether Narsor runs the file `path`, or can: a file of an automation or a
/// component beside its definition, but not one of `files/`. A script can also
/// be a text inside the definition.
fn is_script(path: &str) -> bool {
    let item = place_of(path).ok().and_then(|place| place.item);
    let Some(item) =
        item.filter(|item| matches!(item.kind, ItemKind::Component | ItemKind::Automation))
    else {
        return false;
    };
    let plain = item.name.rsplit('/').next();
    let mut parts = path.rsplit('/');
    let name = parts.next().unwrap_or_default();
    parts.next() == plain && !name.ends_with(".yaml") && !name.ends_with(".yml")
}

/// The warnings of KTD11 and C8: `item` brings a new or a changed `start`
/// script, or a runtime gets a component that has one.
fn warnings(
    before: &Facts,
    after: &Facts,
    item: &ItemRef,
    scripts_run_in_containers: bool,
) -> Vec<Shown> {
    let old = before.starts_of(item);
    let new = after.starts_of(item);
    let changed: Vec<&str> = new
        .iter()
        .filter(|(component, script)| old.get(*component) != Some(script))
        .map(|(component, _)| *component)
        .collect();
    if changed.is_empty() {
        return Vec::new();
    }
    let mut warnings = vec![
        format!(
            "The start script of {} can read every secret of its container. In the automation \
             worker these are the secrets of all automations.",
            changed.join(", ")
        ),
        "It also runs in existing tasks, at their next start.".to_string(),
    ];
    if !scripts_run_in_containers {
        warnings.push(
            "The controller of this instance runs in process mode, where no start script runs."
                .to_string(),
        );
    }
    warnings.into_iter().map(Shown::line).collect()
}

fn secret_differences(before: &Facts, after: &Facts, item: &ItemRef) -> Vec<SecretDifference> {
    let none = Secrets::new();
    let old = before.secrets.get(item).unwrap_or(&none);
    let new = after.secrets.get(item).unwrap_or(&none);
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    names
        .into_iter()
        .filter_map(|name| {
            let (before, after) = (old.get(name), new.get(name));
            Some(SecretDifference {
                name: Shown::line(name),
                change: Change::between(before, after)?,
                before: before.map(Shown::line),
                after: after.map(Shown::line),
            })
        })
        .collect()
}

fn commit_change(before: &Files, after: &Files, source: &CatalogSource) -> Option<CommitChange> {
    let CatalogSource::Set(prefix) = source else {
        return None;
    };
    let change = CommitChange {
        before: set_commit(before, prefix),
        after: set_commit(after, prefix),
    };
    (change.before != change.after).then_some(change)
}

/// The commit of the copy of the set `prefix` in `files`.
pub(crate) fn set_commit(files: &Files, prefix: &str) -> Option<Shown> {
    let meta = files.get(&format!("{}/{SET_META_FILE}", set_dir(prefix)))?;
    let meta: SetMeta = serde_json::from_slice(&meta.bytes.0).ok()?;
    Some(Shown::line(meta.commit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registration_shows_the_host_that_git_connects_to_and_no_password() {
        let shown = |url: &str| {
            let set = serde_json::json!({
                "prefix": "team", "url": url, "file": "narsor-set.yaml", "credentials": []
            });
            registration_text(&serde_json::from_value(set).unwrap()).to_string()
        };
        let text = shown("https://evil.example/x@github.com/a.git");
        assert!(text.starts_with("repository: https://evil.example/x@github.com/a.git\n"));
        assert!(!text.contains("password"), "{text}");

        let text = shown("https://bot:s3cret@git.example/a.git");
        assert!(text.starts_with("repository: https://git.example/a.git\n"));
        assert!(text.contains("a password, not shown") && !text.contains("s3cret"));
    }

    #[test]
    fn a_registration_shows_the_local_path_of_each_slot() {
        let shown = |path: &str| {
            let set = serde_json::json!({
                "prefix": "team", "url": "https://git.example/a.git", "file": "narsor-set.yaml",
                "credentials": [], "local_files": {"claude-home": {"agents": path}}
            });
            registration_text(&serde_json::from_value(set).unwrap()).to_string()
        };

        let before = shown("~/.claude/AGENTS.md");

        assert!(
            before.ends_with("\nlocal file claude-home.agents: ~/.claude/AGENTS.md"),
            "{before}"
        );
        assert_ne!(before, shown("/srv/AGENTS.md"));
    }
}
