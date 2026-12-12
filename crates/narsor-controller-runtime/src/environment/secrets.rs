//! The secret references an environment collects.

use std::collections::BTreeMap;

use narsor_model::domain::runtime_catalog::TaskImageConfig;
use narsor_model::domain::{SecretDelivery, SecretReference};

/// The secret references a task collects, deduplicated by name.
#[derive(Debug, Default)]
pub struct SecretSet(BTreeMap<String, SecretReference>);

impl SecretSet {
    /// Adds `reference`, refusing one whose name the set holds with another
    /// delivery, and one delivered to the target (an environment variable
    /// or a file) of another secret. The refusal names both.
    pub fn insert_unique(&mut self, reference: SecretReference) -> Result<(), String> {
        if let Some(present) = self.0.get(&reference.name) {
            if present.delivery != reference.delivery {
                return Err(format!(
                    "secret '{}' is delivered as {} and as {}",
                    reference.name, present.delivery, reference.delivery
                ));
            }
        }
        if let Some(other) = self
            .0
            .values()
            .find(|other| other.name != reference.name && other.delivery == reference.delivery)
        {
            return Err(format!(
                "secrets '{}' and '{}' are both delivered as {}",
                other.name, reference.name, reference.delivery
            ));
        }
        self.insert(reference);
        Ok(())
    }

    /// Adds `reference` without a check, replacing one of the same name.
    pub fn insert(&mut self, reference: SecretReference) {
        self.0.insert(reference.name.clone(), reference);
    }

    /// The references, in name order.
    pub fn into_references(self) -> Vec<SecretReference> {
        self.0.into_values().collect()
    }
}

/// One secret the global task image or one of its components declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredSecret {
    /// The secret's name.
    pub name: String,
    /// How the runner receives it.
    pub delivery: SecretDelivery,
    /// The tool it is for: the component's name, `task-image` for the
    /// image's own secrets.
    pub tool: String,
    /// Who declares it, for a refusal: `runtime.yaml task_image` or
    /// `runtime.yaml task_image component '<name>'`.
    pub wanted_by: String,
}

/// Every secret the global task image and its components declare, in the
/// order they are written. An entry without exactly one delivery is left
/// out: the catalogue's problems refuse it before this is read.
pub fn task_image_secrets(global: &TaskImageConfig) -> Vec<DeclaredSecret> {
    let image = global.secrets.iter().map(|secret| {
        (
            secret,
            "task-image".to_string(),
            "runtime.yaml task_image".to_string(),
        )
    });
    let components = global.components.iter().flat_map(|component| {
        component.secrets.iter().map(move |secret| {
            let wanted_by = format!("runtime.yaml task_image component '{}'", component.name);
            (secret, component.name.clone(), wanted_by)
        })
    });
    image
        .chain(components)
        .filter_map(|(secret, tool, wanted_by)| {
            let delivery = match (&secret.env, &secret.file) {
                (Some(env), None) => SecretDelivery::Env(env.clone()),
                (None, Some(file)) => SecretDelivery::File(file.clone()),
                _ => return None,
            };
            Some(DeclaredSecret {
                name: secret.name.clone(),
                delivery,
                tool,
                wanted_by,
            })
        })
        .collect()
}
