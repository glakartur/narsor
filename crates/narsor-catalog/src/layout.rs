//! The paths a catalogue may hold, and what each of them belongs to.
//!
//! ```text
//! catalog-sets.yaml
//! workflows/<name>.yaml   queues/<name>.yaml
//! repositories/<name>.yaml   profiles/<name>.yaml      (or .yml)
//! automations/<name>/…
//! runtime/runtime-runner.yaml   runtime/runtime-automation.yaml
//! runtime/components/<name>/…
//! sets/<prefix>/set.json
//! sets/<prefix>/{workflows,queues,repositories}/<name>.yaml
//! sets/<prefix>/{automations,components}/<name>/…
//! sets/<prefix>/runtime/runner.yaml   sets/<prefix>/runtime/automations.yaml
//! ```
//!
//! A path can come from another computer, so the rule names what is
//! permitted and refuses everything else.

use std::fmt;

use narsor_protocol::controller::RuntimeKind;
use narsor_shared::catalog_paths::{
    set_runtime_kind, AUTOMATIONS_DIR, CATALOG_SETS_FILE, COMPONENTS_DIR, PROFILES_DIR, QUEUES_DIR,
    REPOSITORIES_DIR, RUNTIME_DIR, SETS_DIR, WORKFLOWS_DIR,
};

use crate::domain::catalog_set::{qualify, set_prefix_problem};
use crate::domain::runtime_catalog::is_relative_inside;
use crate::sets::store::SET_META_FILE;
use crate::EXTENSIONS;

/// The folder of git, which no path may name: git would read its
/// configuration and run its hooks.
const GIT_DIR: &str = ".git";

/// Where a file of a catalogue comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CatalogSource {
    /// The owner's folder.
    Own,
    /// The catalog set with this prefix.
    Set(String),
}

impl CatalogSource {
    /// The source of `path`, also for a path the layout does not permit.
    pub fn of(path: &str) -> Self {
        let mut parts = path.split('/');
        match (parts.next(), parts.next()) {
            (Some(SETS_DIR), Some(prefix)) => Self::Set(prefix.to_string()),
            _ => Self::Own,
        }
    }
}

impl fmt::Display for CatalogSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Own => f.write_str("own folder"),
            Self::Set(prefix) => write!(f, "set '{prefix}'"),
        }
    }
}

/// The kinds of items a catalogue holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemKind {
    Workflow,
    Automation,
    Queue,
    Repository,
    Profile,
    Runtime,
    Component,
}

impl ItemKind {
    /// The kind as a message names one item of it.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Workflow => "workflow",
            Self::Automation => "automation",
            Self::Queue => "queue",
            Self::Repository => "repository",
            Self::Profile => "profile",
            Self::Runtime => "runtime",
            Self::Component => "component",
        }
    }
}

/// One item of a catalogue: one file, or one folder of an automation or a
/// component.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CatalogItem {
    pub kind: ItemKind,
    /// The plain name, or `<prefix>/<name>` for an item of a set.
    pub name: String,
}

impl fmt::Display for CatalogItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} '{}'", self.kind.noun(), self.name)
    }
}

/// What a file of a catalogue belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPlace {
    pub source: CatalogSource,
    /// `None` for the registrations and the metadata of a set.
    pub item: Option<CatalogItem>,
}

/// What the file `path` (relative to the catalogue, with `/` between its
/// parts) belongs to, or why a catalogue may not hold it.
pub fn place_of(path: &str) -> Result<CatalogPlace, String> {
    if !is_relative_inside(path) {
        return Err("it is not a relative path inside the catalogue".to_string());
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.iter().any(|part| part.eq_ignore_ascii_case(GIT_DIR)) {
        return Err(format!("a catalogue may not hold '{GIT_DIR}'"));
    }
    let source = CatalogSource::of(path);
    let found = match parts.as_slice() {
        [CATALOG_SETS_FILE] => Some(None),
        [SETS_DIR, prefix, rest @ ..] if set_prefix_problem(prefix).is_none() => match rest {
            [SET_META_FILE] => Some(None),
            // An instance's own settings: a set has no profiles.
            [PROFILES_DIR, ..] => None,
            [COMPONENTS_DIR, name, _, ..] => folder_item(ItemKind::Component, name),
            [RUNTIME_DIR, file] => set_runtime_kind(file).map(|kind| {
                Some(CatalogItem {
                    kind: ItemKind::Runtime,
                    name: kind.definition_name().to_string(),
                })
            }),
            _ => item_of(rest),
        }
        .map(|item: Option<CatalogItem>| {
            item.map(|item| CatalogItem {
                name: qualify(prefix, &item.name),
                ..item
            })
        }),
        [RUNTIME_DIR, COMPONENTS_DIR, name, _, ..] => folder_item(ItemKind::Component, name),
        [RUNTIME_DIR, file] => RuntimeKind::ALL
            .into_iter()
            .map(RuntimeKind::definition_name)
            .find(|name| *file == format!("{name}.yaml"))
            .map(|name| {
                Some(CatalogItem {
                    kind: ItemKind::Runtime,
                    name: name.to_string(),
                })
            }),
        rest => item_of(rest),
    };
    match found {
        Some(item) => Ok(CatalogPlace { source, item }),
        None => Err("it is not a file of a catalogue".to_string()),
    }
}

/// The item of a path that is the same in the owner's folder and in a set.
fn item_of(parts: &[&str]) -> Option<Option<CatalogItem>> {
    let kind = match parts {
        [AUTOMATIONS_DIR, name, _, ..] => return folder_item(ItemKind::Automation, name),
        [WORKFLOWS_DIR, _] => ItemKind::Workflow,
        [QUEUES_DIR, _] => ItemKind::Queue,
        [REPOSITORIES_DIR, _] => ItemKind::Repository,
        [PROFILES_DIR, _] => ItemKind::Profile,
        _ => return None,
    };
    let (stem, extension) = parts[1].rsplit_once('.')?;
    if !EXTENSIONS.contains(&extension) {
        return None;
    }
    folder_item(kind, stem)
}

/// The item `name`. A hidden one is refused: the loaders skip it, so it would
/// be sent and never checked.
fn folder_item(kind: ItemKind, name: &str) -> Option<Option<CatalogItem>> {
    (!name.is_empty() && !name.starts_with('.')).then(|| {
        Some(CatalogItem {
            kind,
            name: name.to_string(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_path_of_the_layout_has_a_place() {
        let item = |path: &str| {
            place_of(path)
                .unwrap_or_else(|problem| panic!("{path}: {problem}"))
                .item
                .map(|item| item.to_string())
        };
        assert_eq!(item("catalog-sets.yaml"), None);
        assert_eq!(item("sets/team/set.json"), None);
        for (path, expected) in [
            ("workflows/review.yml", "workflow 'review'"),
            ("profiles/default.yaml", "profile 'default'"),
            ("runtime/runtime-runner.yaml", "runtime 'runtime-runner'"),
            (
                "runtime/components/glab/files/.config/a",
                "component 'glab'",
            ),
            (
                "sets/team/components/glab/start.sh",
                "component 'team/glab'",
            ),
            ("sets/team/queues/mr.yaml", "queue 'team/mr'"),
            (
                "sets/team/runtime/runner.yaml",
                "runtime 'team/runtime-runner'",
            ),
            (
                "sets/team/runtime/automations.yaml",
                "runtime 'team/runtime-automation'",
            ),
        ] {
            assert_eq!(item(path).as_deref(), Some(expected), "{path}");
        }

        for path in [
            "",
            "/etc/passwd",
            "workflows/../../x.yaml",
            "workflows\\x.yaml",
            "README.md",
            "workflows/a.txt",
            "workflows/deep/a.yaml",
            "queues/.hidden.yaml",
            "automations/loose.sh",
            "runtime/other.yaml",
            "sets/team/profiles/default.yaml",
            "sets/team/runtime/runtime-runner.yaml",
            "sets/team/runtime/other.yaml",
            "sets/team/runtime/components/x/install.sh",
            "sets/Team/workflows/a.yaml",
            "sets/.generations/x/workflows/a.yaml",
            "automations/x/.git/config",
            "runtime/components/x/files/.GIT/hooks/post-checkout",
        ] {
            assert!(place_of(path).is_err(), "{path}");
        }
    }
}
