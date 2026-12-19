//! The secret references an environment collects.

use std::collections::BTreeMap;

use narsor_model::domain::SecretReference;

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
