//! The secrets that an approval needs a value for, and where the owner stores
//! it (R12). A value is never read here and never part of a catalogue.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use narsor_catalog::layout::ItemKind;
use narsor_model::domain::is_reference_name;
use narsor_protocol::controller::{ImageCapability, RuntimeKey, RuntimeKind};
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
    for (item, secrets) in &after.secrets {
        let Some(runtime) = reader_of(item, target) else {
            continue;
        };
        // The validation names a secret with an impossible name. Here it would
        // become a part of a command.
        for name in secrets.keys().filter(|name| is_reference_name(name)) {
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
            store: Shown::line(store(name, runtime, on_kubernetes, local.is_some())),
        })
        .collect()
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

fn store(name: &str, runtime: RuntimeKind, on_kubernetes: bool, is_local: bool) -> String {
    match (on_kubernetes, runtime) {
        (true, RuntimeKind::Runner) => format!(
            "add the key '{name}' to the task Secret of the namespace (task_secret of \
             backend.yaml, narsor-task-secrets by default)"
        ),
        (true, RuntimeKind::Automation) => {
            format!("add the key '{name}' to the Secret 'narsor-observer-secrets'")
        }
        (false, _) => {
            let place = if is_local {
                ""
            } else {
                ", on the computer of the server"
            };
            format!("`narsor-cli secret set {name} --runtime {runtime} < file`{place}")
        }
    }
}
