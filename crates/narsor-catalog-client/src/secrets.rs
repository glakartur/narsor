//! The secrets that an approval needs a value for, and where the owner stores
//! it (R12). A value is never read here and never part of a catalogue.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use narsor_catalog::layout::{CatalogSource, ItemKind};
use narsor_model::domain::is_reference_name;
use narsor_protocol::controller::{ImageCapability, RuntimeKey, RuntimeKind, SecretRuntime};
use narsor_shared::automation_secrets::AutomationSecretsDir;
use narsor_shared::task_secrets::task_secrets_dir;
use serde::Serialize;

use crate::choice::Choice;
use crate::facts::{Facts, ItemRef};
use crate::shown::Shown;

/// Where the values are when the instance runs on this computer.
#[derive(Debug, Clone)]
pub struct LocalSecrets {
    tasks: PathBuf,
    automations: PathBuf,
}

impl LocalSecrets {
    /// Those of the daemon with the state root `state_root`; `automations` is
    /// the setting `server.observer.secrets_dir`.
    pub fn of(state_root: &Path, automations: Option<PathBuf>) -> Self {
        Self {
            tasks: task_secrets_dir(state_root),
            automations: AutomationSecretsDir::new(state_root, automations)
                .dir()
                .to_path_buf(),
        }
    }

    fn has(&self, runtime: RuntimeKind, name: &str) -> bool {
        let dir = match runtime {
            RuntimeKind::Runner => &self.tasks,
            RuntimeKind::Automation => &self.automations,
        };
        dir.join(name).is_file()
    }
}

/// A secret that needs a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretNeed {
    pub name: Shown,
    /// Who gets the value. The two values of one name are separate.
    pub runtime: RuntimeKind,
    /// The items that name it.
    pub items: Vec<Shown>,
    /// The sources of those items.
    pub sources: Vec<Choice>,
    /// `true`: it has no value. `false`: it is new with this approval, and
    /// this computer cannot see whether the instance has a value.
    pub is_missing: bool,
    /// How the owner stores the value.
    pub store: Shown,
}

/// The secrets of `after` without a value, or where that is not known, the
/// ones that `before` does not name for the same item.
pub(crate) fn needs(
    before: &Facts,
    after: &Facts,
    target: Option<&ImageCapability>,
    local: Option<&LocalSecrets>,
) -> Vec<SecretNeed> {
    // The secrets of a cluster are not on this computer, also with a daemon
    // here.
    let on_kubernetes = matches!(target, Some(ImageCapability::Registry { .. }));
    let local = local.filter(|_| !on_kubernetes);
    let mut found: BTreeMap<(RuntimeKind, &String), BTreeSet<&ItemRef>> = BTreeMap::new();
    for (runtime, item, name) in declared(after, target) {
        let is_needed = match local {
            Some(local) => !local.has(runtime, name),
            None => !before
                .secrets
                .get(item)
                .is_some_and(|secrets| secrets.contains_key(name)),
        };
        if is_needed {
            found.entry((runtime, name)).or_default().insert(item);
        }
    }
    found
        .into_iter()
        .map(|((runtime, name), items)| SecretNeed {
            name: Shown::line(name),
            runtime,
            items: items.iter().map(|item| Shown::line(&item.key)).collect(),
            sources: items
                .iter()
                .map(|item| Choice::of(&item.source))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            is_missing: local.is_some(),
            store: Shown::line(store(name, runtime)),
        })
        .collect()
}

/// A secret that the catalogue declares, whether it has a value or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeclaredSecret {
    pub name: Shown,
    /// Who gets the value. The two values of one name are separate.
    pub runtime: SecretRuntime,
    /// The items that name it.
    pub items: Vec<Shown>,
}

/// The secrets that `facts` declare and that a runtime of `target` gets, by
/// runtime and name.
pub(crate) fn declared_secrets(
    facts: &Facts,
    target: Option<&ImageCapability>,
) -> Vec<DeclaredSecret> {
    declared_secrets_of(facts, target, None)
}

/// [`declared_secrets`] of the items of the set `prefix` alone; `None`: of
/// every item.
pub(crate) fn declared_secrets_of(
    facts: &Facts,
    target: Option<&ImageCapability>,
    prefix: Option<&str>,
) -> Vec<DeclaredSecret> {
    let mut found: BTreeMap<(SecretRuntime, &String), BTreeSet<&String>> = BTreeMap::new();
    let is_wanted = |item: &ItemRef| {
        prefix.is_none_or(|prefix| item.source == CatalogSource::Set(prefix.to_string()))
    };
    for (runtime, item, name) in declared(facts, target).filter(|(_, item, _)| is_wanted(item)) {
        let runtime = match runtime {
            RuntimeKind::Runner => SecretRuntime::Runner,
            RuntimeKind::Automation => SecretRuntime::Automation,
        };
        found.entry((runtime, name)).or_default().insert(&item.key);
    }
    found
        .into_iter()
        .map(|((runtime, name), items)| DeclaredSecret {
            name: Shown::line(name),
            runtime,
            items: items.into_iter().map(Shown::line).collect(),
        })
        .collect()
}

/// Each secret name of `facts` with the item that names it and whose value
/// it is.
fn declared<'a>(
    facts: &'a Facts,
    target: Option<&'a ImageCapability>,
) -> impl Iterator<Item = (RuntimeKind, &'a ItemRef, &'a String)> {
    facts.secrets.iter().flat_map(move |(item, secrets)| {
        let runtime = reader_of(item, target);
        // The validation names a secret with an impossible name. Here it would
        // become a part of a command.
        secrets
            .keys()
            .filter(|name| is_reference_name(name))
            .filter_map(move |name| Some((runtime?, item, name)))
    })
}

/// Whose value `item` gets. A component is named by its runtimes, which are
/// items too, and a registration only permits names to its set. A set's
/// runtime reads the same store as the owner's runtime of its kind.
fn reader_of(item: &ItemRef, target: Option<&ImageCapability>) -> Option<RuntimeKind> {
    let (kind, name) = item.key.split_once('/')?;
    let reader = if kind == ItemKind::Automation.noun() {
        return Some(RuntimeKind::Automation);
    } else if kind == ItemKind::Runtime.noun() {
        RuntimeKey::from_name(name)?.kind()
    } else if [ItemKind::Profile.noun(), ItemKind::Repository.noun()].contains(&kind) {
        RuntimeKind::Runner
    } else {
        return None;
    };
    // In process mode a task gets no secret, and a component has no effect.
    (target != Some(&ImageCapability::None)).then_some(reader)
}

/// How the owner stores the value of `name`: the command reaches the
/// server of the client on every backend.
fn store(name: &str, runtime: RuntimeKind) -> String {
    format!("`narsor-cli secret set {name} --runtime {runtime} < file`")
}

#[cfg(test)]
mod tests {
    use narsor_catalog::layout::CatalogSource;
    use narsor_protocol::controller::ImageUser;

    use super::*;

    fn facts(declared: &[(&str, &[&str])]) -> Facts {
        let mut facts = Facts::default();
        for (item, names) in declared {
            let secrets = names
                .iter()
                .map(|name| (name.to_string(), "env".to_string()))
                .collect();
            let item = ItemRef {
                source: CatalogSource::Own,
                key: item.to_string(),
            };
            facts.secrets.insert(item, secrets);
        }
        facts
    }

    fn entries(found: &[DeclaredSecret]) -> Vec<(&str, SecretRuntime, Vec<&str>)> {
        found
            .iter()
            .map(|secret| {
                let items = secret.items.iter().map(Shown::as_str).collect();
                (secret.name.as_str(), secret.runtime, items)
            })
            .collect()
    }

    #[test]
    fn declared_secrets_follow_the_approval_rules() {
        let facts = facts(&[
            ("runtime/runtime-runner", &["GH_TOKEN", "bad name"]),
            ("automation/nightly", &["SLACK_HOOK"]),
            ("repository/app", &["DEPLOY_KEY"]),
        ]);
        let docker = ImageCapability::Docker {
            daemon_id: "daemon".into(),
            user: ImageUser {
                uid: 1000,
                gid: 1000,
            },
        };

        assert_eq!(
            entries(&declared_secrets(&facts, Some(&docker))),
            [
                ("DEPLOY_KEY", SecretRuntime::Runner, vec!["repository/app"]),
                (
                    "GH_TOKEN",
                    SecretRuntime::Runner,
                    vec!["runtime/runtime-runner"]
                ),
                (
                    "SLACK_HOOK",
                    SecretRuntime::Automation,
                    vec!["automation/nightly"]
                ),
            ]
        );
        assert_eq!(
            entries(&declared_secrets(&facts, Some(&ImageCapability::None))),
            [(
                "SLACK_HOOK",
                SecretRuntime::Automation,
                vec!["automation/nightly"]
            )]
        );
    }
}
