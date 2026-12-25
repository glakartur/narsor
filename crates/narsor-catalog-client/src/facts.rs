//! What the files of a catalogue mean, as far as the owner must see it: the
//! runtimes, and which item gets which secret.

use std::collections::BTreeMap;
use std::path::Path;

use narsor_catalog::automations::AutomationCatalog;
use narsor_catalog::layout::{place_of, CatalogItem, CatalogSource, ItemKind};
use narsor_catalog::profiles::CatalogReader;
use narsor_catalog::registry::RepositoryRegistry;
use narsor_catalog::sets::set_prefixes;
use narsor_model::domain::runtime_catalog::{check_component, load_runtime, RuntimeDefinition};
use narsor_model::domain::ComponentSecret;
use narsor_protocol::controller::{RuntimeKey, RuntimeKind};
use narsor_shared::catalog_paths::CatalogPaths;
use narsor_shared::qualified_name::split_qualified;

use crate::compose::registrations;
use crate::files::Files;

/// The key of the registration of a set among the items of its source.
pub(crate) const REGISTRATION_KEY: &str = "registration";

/// One item of one source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ItemRef {
    pub source: CatalogSource,
    /// [`item_key`], [`REGISTRATION_KEY`], or a file that belongs to no item.
    pub key: String,
}

/// How an item is named: `workflow/build`, or `component/team/tool` in a set.
pub(crate) fn item_key(item: &CatalogItem) -> String {
    format!("{}/{}", item.kind.noun(), item.name)
}

/// The item that the file `path` belongs to.
pub(crate) fn item_of(path: &str) -> ItemRef {
    let source = CatalogSource::of(path);
    let key = match place_of(path).ok().and_then(|place| place.item) {
        Some(item) => item_key(&item),
        None => path.rsplit('/').next().unwrap_or(path).to_string(),
    };
    ItemRef { source, key }
}

/// The secrets of one item: how each one is delivered, by its name.
pub(crate) type Secrets = BTreeMap<String, String>;

/// The facts of one catalogue.
#[derive(Default)]
pub(crate) struct Facts {
    /// The owner's runtimes and those of the sets that bring their own.
    pub runtimes: BTreeMap<RuntimeKey, RuntimeDefinition>,
    /// The text of the `start` script of each component that has one.
    pub starts: BTreeMap<String, String>,
    pub secrets: BTreeMap<ItemRef, Secrets>,
}

impl Facts {
    /// Reads the catalogue in `dir`, whose files are `files`. An item that
    /// cannot be read has no facts: the validation names it.
    pub fn read(dir: &Path, files: &Files) -> Self {
        let mut facts = Self::default();
        for key in runtime_keys(dir) {
            let Ok(runtime) = load_runtime(dir, &key) else {
                continue;
            };
            let holder = named(ItemKind::Runtime, &key.to_string());
            for component in &runtime.image.components {
                for secret in &component.secrets {
                    let how = format!("{} (component {})", secret.delivery, component.name);
                    facts.add(holder.clone(), &secret.name, how);
                }
            }
            facts.runtimes.insert(key, runtime);
        }
        facts.read_items(dir, files);
        for automation in AutomationCatalog::new(dir).load().automations.values() {
            for secret in &automation.secrets {
                let holder = named(ItemKind::Automation, &automation.name);
                facts.add(holder, &secret.name, format!("env {}", secret.env));
            }
        }
        if let Ok(listing) = RepositoryRegistry::new(dir).list() {
            for entry in &listing.entries {
                if let Some(secret) = &entry.git_credential {
                    let holder = named(ItemKind::Repository, &entry.id);
                    facts.add(holder, secret, "access to the repository".to_string());
                }
            }
        }
        for entry in registrations(files).entries {
            let holder = ItemRef {
                source: CatalogSource::Set(entry.set.prefix),
                key: REGISTRATION_KEY.to_string(),
            };
            for secret in &entry.set.credentials {
                let how = "access to repositories that the set names".to_string();
                facts.add(holder.clone(), secret, how);
            }
        }
        facts
    }

    fn read_items(&mut self, dir: &Path, files: &Files) {
        let mut items: Vec<CatalogItem> = files
            .keys()
            .filter_map(|path| place_of(path).ok()?.item)
            .collect();
        items.sort();
        items.dedup();
        for item in items {
            match item.kind {
                ItemKind::Component => {
                    if let Ok(component) = check_component(dir, &item.name) {
                        if let Some(script) = component.start.script {
                            self.starts.insert(item.name.clone(), script);
                        }
                        for ComponentSecret { name, delivery } in &component.image.secrets {
                            let holder = named(ItemKind::Component, &item.name);
                            self.add(holder, name, delivery.to_string());
                        }
                    }
                }
                ItemKind::Profile => {
                    if let Ok(Some(profile)) = CatalogReader::new(dir).profile(&item.name) {
                        for secret in &profile.secrets {
                            let Some(delivery) = secret.delivery() else {
                                continue;
                            };
                            let holder = named(ItemKind::Profile, &item.name);
                            self.add(holder, &secret.name, delivery.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn add(&mut self, holder: ItemRef, secret: &str, delivery: String) {
        self.secrets
            .entry(holder)
            .or_default()
            .entry(secret.to_string())
            .and_modify(|all| {
                all.push_str(", ");
                all.push_str(&delivery);
            })
            .or_insert(delivery);
    }

    /// The `start` scripts that run because of `item`: that of a component, or
    /// those of the components of a runtime.
    pub fn starts_of(&self, item: &ItemRef) -> BTreeMap<&str, &str> {
        let is_of_item = |component: &str| {
            named(ItemKind::Component, component) == *item
                || self.runtimes.iter().any(|(key, runtime)| {
                    let components = &runtime.image.components;
                    named(ItemKind::Runtime, &key.to_string()) == *item
                        && components.iter().any(|named| named.name == component)
                })
        };
        self.starts
            .iter()
            .filter(|(component, _)| is_of_item(component))
            .map(|(component, script)| (component.as_str(), script.as_str()))
            .collect()
    }

    /// The components that no runtime names, in `files`.
    pub fn unused_components(&self, files: &Files) -> Vec<String> {
        let mut unused: Vec<String> = files
            .keys()
            .filter_map(|path| place_of(path).ok()?.item)
            .filter(|item| item.kind == ItemKind::Component)
            .map(|item| item.name)
            .filter(|name| {
                !self.runtimes.values().any(|runtime| {
                    let components = &runtime.image.components;
                    components.iter().any(|component| component.name == *name)
                })
            })
            .collect();
        unused.sort();
        unused.dedup();
        unused
    }
}

/// Every runtime the catalogue in `dir` may define: the owner's two and the
/// two of each set copy.
fn runtime_keys(dir: &Path) -> Vec<RuntimeKey> {
    let sets = set_prefixes(&CatalogPaths::new(dir).sets_dir());
    let sets = std::iter::once(None).chain(sets.iter().map(|prefix| Some(prefix.as_str())));
    sets.flat_map(|set| RuntimeKind::ALL.map(|kind| RuntimeKey::new(set, kind)))
        .collect()
}

fn named(kind: ItemKind, name: &str) -> ItemRef {
    let source = match split_qualified(name) {
        Some((prefix, _)) => CatalogSource::Set(prefix.to_string()),
        None => CatalogSource::Own,
    };
    ItemRef {
        source,
        key: item_key(&CatalogItem {
            kind,
            name: name.to_string(),
        }),
    }
}
