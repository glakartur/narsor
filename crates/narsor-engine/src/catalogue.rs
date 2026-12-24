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
//! snapshots of the directory `server.catalog` ([`LiveCatalogue`]), which its
//! owner may edit at any time: such a snapshot names the directory and keeps
//! nothing of its content.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use narsor_catalog::digest::sha256_hex;
use narsor_catalog::manifest;
use narsor_catalog::profiles::{CatalogReadError, CatalogReader};
use narsor_catalog::worker_definition::{start_manifest, worker_definition};
use narsor_protocol::controller::{
    AutomationWorkerComponent, CatalogueManifest, CatalogueVersionId, ComponentStartManifest,
    KeptImages, PublishedTaskImage, RuntimeKind,
};

use crate::automations::{
    AutomationCatalog, AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use crate::catalog_sets::{has_file_item, set_prefixes};
use crate::domain::catalog_set::{resolve_reference, Lookup, SetItemKind};
use crate::domain::runtime_catalog::{load_runtime, RuntimeError};
use crate::domain::WorkflowDefinition;
use crate::environment::LaunchError;
use crate::persistence::CatalogPaths;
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

/// The directory `server.catalog`, read as it is at each read.
#[derive(Debug, Clone)]
pub struct LiveCatalogue {
    directory: PathBuf,
    workflows: WorkflowResolver,
}

impl LiveCatalogue {
    /// The catalogue in `directory`, whose workflows `workflows` finds.
    pub fn new(directory: impl Into<PathBuf>, workflows: WorkflowResolver) -> Self {
        Self {
            directory: directory.into(),
            workflows,
        }
    }
}

impl CatalogueHandle for LiveCatalogue {
    fn snapshot(&self) -> Arc<CatalogueSnapshot> {
        Arc::new(CatalogueSnapshot::over(
            self.directory.clone(),
            self.workflows.clone(),
            None,
        ))
    }
}

/// An approved version, by its manifest.
#[derive(Debug, Clone)]
pub struct CatalogueVersion {
    id: CatalogueVersionId,
    manifest: CatalogueManifest,
    /// [`CatalogueSnapshot::automation_worker_definition`], made at its first
    /// use: every claim compares with it, and the files never change.
    automation_worker: OnceLock<String>,
    /// What the components bring to a start, read at its first use.
    start: OnceLock<VersionStart>,
}

/// What the components of both runtimes of a version bring to the start of a
/// container.
#[derive(Debug, Clone, Default)]
struct VersionStart {
    manifests: BTreeMap<RuntimeKind, Vec<ComponentStartManifest>>,
    /// The files and the scripts by the hash of their content.
    content: HashMap<String, Arc<[u8]>>,
}

impl VersionStart {
    fn read(directory: &Path) -> Result<Self, RuntimeError> {
        let mut read = Self::default();
        for kind in [RuntimeKind::Runner, RuntimeKind::Automation] {
            let runtime = match load_runtime(directory, kind) {
                Ok(runtime) => runtime,
                Err(RuntimeError::NotDefined { .. }) => continue,
                Err(error) => return Err(error),
            };
            let manifests = runtime.start.iter().map(start_manifest).collect();
            read.manifests.insert(kind, manifests);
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

    /// The image record of `kind`. Its generation is the number of the
    /// version: the two runtimes have no generations of their own.
    pub fn image(&self, kind: RuntimeKind) -> Option<PublishedTaskImage> {
        let record = self.manifest.content.images.get(&kind)?;
        Some(PublishedTaskImage {
            generation: self.manifest.number,
            published_at: self.manifest.activated_at,
            record: record.clone(),
        })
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
    /// The version of `manifest`, whose files are in `directory`. Only its
    /// own workflows and the built-in ones count, not those of the user that
    /// runs the server.
    pub fn of_version(directory: PathBuf, manifest: CatalogueManifest) -> Self {
        let workflows = WorkflowResolver::with_user_dir(&directory, None);
        let version = CatalogueVersion {
            id: manifest::version_id(&manifest),
            manifest,
            automation_worker: OnceLock::new(),
            start: OnceLock::new(),
        };
        Self::over(directory, workflows, Some(version))
    }

    fn over(
        directory: PathBuf,
        workflows: WorkflowResolver,
        version: Option<CatalogueVersion>,
    ) -> Self {
        Self {
            repositories: RepositoryRegistry::new(&directory),
            directory,
            workflows,
            version,
        }
    }

    /// Where the files are. Valid while the snapshot lives.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The approved version, `None` for `server.catalog`.
    pub fn version(&self) -> Option<&CatalogueVersion> {
        self.version.as_ref()
    }

    /// The identity of what a worker must run from to get the scripts of this
    /// approved version ([`worker_definition`]). `None` without a version, and
    /// for one that has no image for the automations.
    pub fn automation_worker_definition(&self) -> Result<Option<&str>, RuntimeError> {
        let Some(version) = &self.version else {
            return Ok(None);
        };
        let images = &version.manifest.content.images;
        let Some(record) = images.get(&RuntimeKind::Automation) else {
            return Ok(None);
        };
        if let Some(known) = version.automation_worker.get() {
            return Ok(Some(known));
        }
        let start = self.start_manifests(RuntimeKind::Automation)?;
        let components = AutomationWorkerComponent::of_record(record);
        let definition = worker_definition(&record.image, &components, &start);
        Ok(Some(version.automation_worker.get_or_init(|| definition)))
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

    /// What the components of the runtime `kind` bring to the start of a
    /// container, in the order their scripts run. Empty without a version:
    /// only what the owner approved runs in every task.
    pub fn start_manifests(
        &self,
        kind: RuntimeKind,
    ) -> Result<Vec<ComponentStartManifest>, RuntimeError> {
        let start = self.version_start()?;
        Ok(start
            .and_then(|start| start.manifests.get(&kind).cloned())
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

    /// The names of the secrets that fetch the registered catalog sets;
    /// `None` when they cannot be told.
    pub fn set_fetch_secrets(&self) -> Option<BTreeSet<String>> {
        AutomationCatalog::new(&self.directory).fetch_secrets()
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
