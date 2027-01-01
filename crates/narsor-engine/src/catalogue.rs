//! The catalogue as one operation of the server reads it.
//!
//! A [`CatalogueHandle`] is shared by everything that reads the catalogue and
//! gives a [`CatalogueSnapshot`]: the directory of one version with its
//! manifest and its image records. An operation takes one snapshot at its
//! start and passes it down, so that an activation in the middle of it never
//! mixes two versions. The `Arc` of the snapshot keeps the files of its
//! version from removal.
//!
//! Until the first approval the server has no version. The handle then gives
//! [`CatalogueSnapshot::unapproved`], which holds the built-in workflows and
//! nothing else, and no task starts ([`CatalogueSnapshot::approved`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use narsor_catalog::digest::sha256_hex;
use narsor_catalog::manifest;
use narsor_catalog::profiles::{CatalogReadError, CatalogReader};
use narsor_catalog::worker_definition::{start_manifest, worker_definition};
use narsor_protocol::controller::{
    AutomationWorkerComponent, CatalogueManifest, CatalogueVersionId, ComponentStartManifest,
    KeptImages, PublishedTaskImage, RuntimeKey, RuntimeKind,
};

use crate::automations::{
    AutomationCatalog, AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use crate::catalog_sets::store::SET_META_FILE;
use crate::catalog_sets::{has_file_item, set_prefixes, SetMeta};
use crate::domain::catalog_set::{resolve_reference, split_qualified, Lookup, SetItemKind};
use crate::domain::runtime_catalog::{load_runtime, RuntimeError};
use crate::domain::task_egress::EgressEntry;
use crate::domain::WorkflowDefinition;
use crate::environment::LaunchError;
use crate::persistence::{read_json, CatalogPaths};
use crate::registry::RepositoryRegistry;
use crate::workflows::WorkflowResolver;

/// Gives the catalogue that is active now.
pub trait CatalogueHandle: Send + Sync {
    /// The snapshot for one operation that starts now.
    fn snapshot(&self) -> Arc<CatalogueSnapshot>;

    /// The snapshots of the versions before the active one that still have
    /// their files: a controller may still fetch what it was told before an
    /// activation. None by default.
    fn superseded(&self) -> Vec<CatalogueSnapshot> {
        Vec::new()
    }

    /// The images of the active version and of every earlier one that still
    /// has its files, with the instance they belong to. `None`, also by
    /// default, when that cannot be told.
    fn kept_images(&self) -> Option<KeptImages> {
        None
    }
}

/// An approved version, by its manifest.
#[derive(Debug, Clone)]
pub struct CatalogueVersion {
    id: CatalogueVersionId,
    manifest: CatalogueManifest,
    /// [`CatalogueSnapshot::automation_worker_definition`] of each automation
    /// runtime with an image, made at its first use: every claim compares
    /// with it, and the files never change.
    automation_workers: OnceLock<BTreeMap<RuntimeKey, String>>,
    /// What the components bring to a start, read at its first use.
    start: OnceLock<VersionStart>,
}

/// What the components of every runtime of a version (the owner's and
/// those of the sets) bring to the start of a container.
#[derive(Debug, Clone, Default)]
struct VersionStart {
    manifests: BTreeMap<RuntimeKey, Vec<ComponentStartManifest>>,
    /// The files and the scripts by the hash of their content.
    content: HashMap<String, Arc<[u8]>>,
}

impl VersionStart {
    fn read(directory: &Path) -> Result<Self, RuntimeError> {
        let mut read = Self::default();
        let sets = set_prefixes(&CatalogPaths::new(directory).sets_dir());
        let sets = std::iter::once(None).chain(sets.iter().map(|prefix| Some(prefix.as_str())));
        let keys = sets.flat_map(|set| RuntimeKind::ALL.map(|kind| RuntimeKey::new(set, kind)));
        for key in keys {
            let runtime = match load_runtime(directory, &key) {
                Ok(runtime) => runtime,
                Err(RuntimeError::NotDefined { .. }) => continue,
                Err(error) => return Err(error),
            };
            let manifests = runtime.start.iter().map(start_manifest).collect();
            read.manifests.insert(key, manifests);
            for start in runtime.start {
                let script = start.script.map(String::into_bytes);
                let files = start.files.into_iter().map(|file| file.content);
                for content in script.into_iter().chain(files) {
                    read.content.insert(sha256_hex(&content), content.into());
                }
            }
        }
        Ok(read)
    }
}

impl CatalogueVersion {
    pub fn id(&self) -> &CatalogueVersionId {
        &self.id
    }

    pub fn manifest(&self) -> &CatalogueManifest {
        &self.manifest
    }

    /// The image record of the runtime `key`. Its generation is the number
    /// of the version: the runtimes have no generations of their own.
    pub fn image(&self, key: &RuntimeKey) -> Option<PublishedTaskImage> {
        let record = self.manifest.content.images.get(key)?;
        Some(PublishedTaskImage {
            generation: self.manifest.number,
            published_at: self.manifest.activated_at,
            record: record.clone(),
        })
    }

    /// The runtime of `kind` that an item of the set `set` uses: the set's
    /// own when this version has an image for it, else the owner's. An item
    /// of the local catalogue and a request without a set (`None`) use the
    /// owner's.
    pub fn runtime_for(&self, kind: RuntimeKind, set: Option<&str>) -> RuntimeKey {
        set.map(|prefix| RuntimeKey::of_set(prefix, kind))
            .filter(|key| self.manifest.content.images.contains_key(key))
            .unwrap_or_else(|| RuntimeKey::owner(kind))
    }

    /// The runtimes of `kind` that have an image in this version: the
    /// owner's first, then those of the sets by prefix.
    pub fn runtimes_with_image(&self, kind: RuntimeKind) -> Vec<RuntimeKey> {
        let images = self.manifest.content.images.keys();
        images.filter(|key| key.kind() == kind).cloned().collect()
    }
}

/// The catalogue of one operation; see the module documentation.
#[derive(Debug)]
pub struct CatalogueSnapshot {
    directory: PathBuf,
    workflows: WorkflowResolver,
    repositories: RepositoryRegistry,
    version: Option<CatalogueVersion>,
}

impl CatalogueSnapshot {
    /// The version of `manifest`, whose files are in `directory`.
    pub fn of_version(directory: PathBuf, manifest: CatalogueManifest) -> Self {
        let version = CatalogueVersion {
            id: manifest::version_id(&manifest),
            manifest,
            automation_workers: OnceLock::new(),
            start: OnceLock::new(),
        };
        Self::over(directory, Some(version))
    }

    /// The state before the first approval. `directory` is a place where no
    /// catalogue is, so that every read finds nothing.
    pub fn unapproved(directory: PathBuf) -> Self {
        Self::over(directory, None)
    }

    fn over(directory: PathBuf, version: Option<CatalogueVersion>) -> Self {
        Self {
            repositories: RepositoryRegistry::new(&directory),
            workflows: WorkflowResolver::new(&directory),
            directory,
            version,
        }
    }

    /// Where the files are. Valid while the snapshot lives.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The approved version, `None` before the first approval.
    pub fn version(&self) -> Option<&CatalogueVersion> {
        self.version.as_ref()
    }

    /// The approved version, or the refusal of what needs one: the built-in
    /// workflows of a server without a version start no task either, because
    /// their environment comes from the catalogue.
    pub fn approved(&self) -> Result<&CatalogueVersion, LaunchError> {
        self.version().ok_or(LaunchError::NoCatalogue)
    }

    /// The image record of the runtime `key`; `None` without a version, and
    /// for one that has no image for this runtime.
    pub fn image(&self, key: &RuntimeKey) -> Option<PublishedTaskImage> {
        self.version()?.image(key)
    }

    /// [`CatalogueVersion::runtime_for`]; the owner's runtime without a
    /// version.
    pub fn runtime_for(&self, kind: RuntimeKind, set: Option<&str>) -> RuntimeKey {
        match self.version() {
            Some(version) => version.runtime_for(kind, set),
            None => RuntimeKey::owner(kind),
        }
    }

    /// The automation runtime whose worker runs the scripts of the
    /// automation `automation`: the runtime of its set when the set has an
    /// automation image, else the owner's. A queue's entry and exit scripts
    /// are its automations' scripts, so this is the one rule for every run
    /// a worker claims, reports or waits for.
    pub fn automation_runtime_of(&self, automation: &str) -> RuntimeKey {
        let set = split_qualified(automation).map(|(prefix, _)| prefix);
        self.runtime_for(RuntimeKind::Automation, set)
    }

    /// The secrets that the automations run by the worker of `key` declare
    /// themselves, by name, sorted: with the secrets of the runtime's
    /// components, the only ones that worker may see.
    pub fn automation_secrets(&self, key: &RuntimeKey) -> Vec<String> {
        let names: BTreeSet<String> = self
            .automations()
            .automations
            .iter()
            .filter(|(name, _)| self.automation_runtime_of(name) == *key)
            .flat_map(|(_, automation)| automation.secrets.iter())
            .map(|secret| secret.name.clone())
            .collect();
        names.into_iter().collect()
    }

    /// The identity of what a worker of the automation runtime `key` must
    /// run from to get the scripts of this approved version
    /// ([`worker_definition`]). `None` without a version, and for one that
    /// has no image for that runtime.
    pub fn automation_worker_definition(
        &self,
        key: &RuntimeKey,
    ) -> Result<Option<&str>, RuntimeError> {
        let Some(version) = &self.version else {
            return Ok(None);
        };
        let all = match version.automation_workers.get() {
            Some(all) => all,
            None => {
                let mut read = BTreeMap::new();
                for key in version.runtimes_with_image(RuntimeKind::Automation) {
                    let record = &version.manifest.content.images[&key];
                    let start = self.start_manifests(&key)?;
                    let components = AutomationWorkerComponent::of_record(record);
                    let secrets = self.automation_secrets(&key);
                    let definition =
                        worker_definition(&record.image, &components, &start, &secrets);
                    read.insert(key, definition);
                }
                version.automation_workers.get_or_init(|| read)
            }
        };
        Ok(all.get(key).map(String::as_str))
    }

    fn version_start(&self) -> Result<Option<&VersionStart>, RuntimeError> {
        let Some(version) = &self.version else {
            return Ok(None);
        };
        if let Some(known) = version.start.get() {
            return Ok(Some(known));
        }
        let read = VersionStart::read(&self.directory)?;
        Ok(Some(version.start.get_or_init(|| read)))
    }

    /// What the components of the runtime `key` bring to the start of a
    /// container, in the order their scripts run. Empty without a version:
    /// only what the owner approved runs in every task.
    pub fn start_manifests(
        &self,
        key: &RuntimeKey,
    ) -> Result<Vec<ComponentStartManifest>, RuntimeError> {
        let start = self.version_start()?;
        Ok(start
            .and_then(|start| start.manifests.get(key).cloned())
            .unwrap_or_default())
    }

    /// The component file or `start` script of this version whose content has
    /// the hash `sha256`. No other file of the catalogue is found here.
    pub fn start_content(&self, sha256: &str) -> Result<Option<Arc<[u8]>>, RuntimeError> {
        let start = self.version_start()?;
        Ok(start.and_then(|start| start.content.get(sha256).cloned()))
    }

    /// The text of the file of the profile `id`, not checked: the controller
    /// checks it when it assembles an environment.
    pub fn profile_text(&self, id: &str) -> Result<Option<String>, CatalogReadError> {
        CatalogReader::new(&self.directory).profile_text(id)
    }

    /// The task egress allowlist entries of the sets of this version, each
    /// with the prefix of its set, by prefix and then in file order. None
    /// before the first approval. The approval checked the entries, so a
    /// copy whose `set.json` cannot be read is left out with a warning.
    pub fn set_egress_entries(&self) -> Vec<(String, EgressEntry)> {
        if self.version.is_none() {
            return Vec::new();
        }
        let sets_dir = CatalogPaths::new(&self.directory).sets_dir();
        let mut entries = Vec::new();
        for prefix in set_prefixes(&sets_dir) {
            let path = sets_dir.join(&prefix).join(SET_META_FILE);
            match read_json::<SetMeta>(&path) {
                Ok(meta) => {
                    entries.extend(meta.egress.into_iter().map(|entry| (prefix.clone(), entry)))
                }
                Err(error) => tracing::warn!(
                    %prefix,
                    %error,
                    "catalogue: the egress entries of a set cannot be read"
                ),
            }
        }
        entries
    }

    /// The workflows, the built-in ones included.
    pub fn workflows(&self) -> &WorkflowResolver {
        &self.workflows
    }

    /// The registered repositories.
    pub fn repositories(&self) -> &RepositoryRegistry {
        &self.repositories
    }

    /// The valid definition of workflow `workflow_id`, as a task create
    /// request would run it: an automation's task create without a version
    /// takes its version.
    pub fn workflow_definition(
        &self,
        workflow_id: &str,
    ) -> Result<WorkflowDefinition, LaunchError> {
        let unknown = |message: String| LaunchError::UnknownWorkflow {
            workflow: workflow_id.to_string(),
            message,
        };
        let resolved = self
            .workflows
            .resolve_name(workflow_id)
            .map_err(|error| unknown(error.to_string()))?;
        let problems = resolved
            .validate()
            .map_err(|error| unknown(error.to_string()))?;
        if !problems.is_empty() {
            return Err(LaunchError::InvalidWorkflow {
                workflow: workflow_id.to_string(),
                problems: problems.iter().map(ToString::to_string).collect(),
            });
        }
        resolved.load().map_err(|error| unknown(error.to_string()))
    }

    /// Whether the repository registry holds an entry `id`.
    pub fn has_repository(&self, id: &str) -> Result<bool, LaunchError> {
        Ok(self.repositories.get(id)?.is_some())
    }

    /// The name `written`, the workflow id or a repository id of a
    /// create-task request, stands for by the lookup rule of catalog sets
    /// (KTD12), as `lookup` says where it is written: the owner's request,
    /// or the script of a set or a local automation's run. A name that
    /// is not found is returned as written, for the usual "not found"
    /// error.
    pub fn resolve_reference(
        &self,
        kind: SetItemKind,
        written: &str,
        lookup: Lookup<'_>,
    ) -> Result<String, LaunchError> {
        let resolved = match kind {
            SetItemKind::Workflow => self.workflows.resolve_reference(written, lookup),
            _ => resolve_reference(
                kind.noun(),
                written,
                lookup,
                |set, plain| has_file_item(&self.directory, set, kind, plain),
                || set_prefixes(&CatalogPaths::new(&self.directory).sets_dir()),
            ),
        };
        resolved.map_err(LaunchError::InvalidReference)
    }

    /// The automations and queues, with a problem for each file that cannot
    /// be used.
    pub fn automations(&self) -> AutomationCatalogLoad {
        AutomationCatalog::new(&self.directory).load()
    }

    /// The text of `automation`'s `phase` script.
    pub fn automation_script(
        &self,
        automation: &str,
        phase: HookPhase,
    ) -> Result<AutomationScript, AutomationCatalogError> {
        AutomationCatalog::new(&self.directory).script(automation, phase)
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use narsor_protocol::controller::{
        CatalogueContent, TaskImageRecord, CATALOGUE_MANIFEST_FORMAT,
    };

    use super::*;

    fn record() -> TaskImageRecord {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "image": { "kind": "registry", "reference": format!("r.test/t@sha256:{:064}", 1) },
            "user": "1000:1000",
            "base": { "reference": "debian:trixie-slim" },
            "definition_hash": "ab".repeat(32),
        }))
        .unwrap()
    }

    #[test]
    fn the_runtime_of_a_set_context_is_the_sets_own_else_the_owners() {
        use RuntimeKind::{Automation, Runner};
        let images = [
            RuntimeKey::owner(Runner),
            RuntimeKey::owner(Automation),
            RuntimeKey::of_set("team", Runner),
        ];
        let manifest = CatalogueManifest {
            format: CATALOGUE_MANIFEST_FORMAT,
            number: 1,
            base: None,
            activated_at: DateTime::UNIX_EPOCH,
            content: CatalogueContent {
                images: images.into_iter().map(|key| (key, record())).collect(),
                ..CatalogueContent::default()
            },
        };
        let snapshot = CatalogueSnapshot::of_version(PathBuf::from("/nonexistent"), manifest);

        for (kind, set, expected) in [
            (Runner, Some("team"), RuntimeKey::of_set("team", Runner)),
            (Automation, Some("team"), RuntimeKey::owner(Automation)),
            (Runner, Some("plain"), RuntimeKey::owner(Runner)),
            (Automation, Some("plain"), RuntimeKey::owner(Automation)),
            (Runner, None, RuntimeKey::owner(Runner)),
        ] {
            assert_eq!(snapshot.runtime_for(kind, set), expected, "{kind} {set:?}");
        }
        let unapproved = CatalogueSnapshot::unapproved(PathBuf::from("/nonexistent"));
        assert_eq!(
            unapproved.runtime_for(Runner, Some("team")),
            RuntimeKey::owner(Runner)
        );
    }
}
