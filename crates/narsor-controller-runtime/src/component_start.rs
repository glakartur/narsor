//! What the components of the active catalogue version bring to the start of
//! a container, as the controller fetched and checked it (KTD11).
//!
//! | Step | Where |
//! | --- | --- |
//! | the server names the files and scripts by hash | [`ActiveRuntime::start`], [`WantedAutomationWorker::start`] |
//! | the controller fetches what it does not have and checks each hash | [`ComponentFiles::fetch`] |
//! | the backend makes one read-only copy of a component for all containers | [`ExecutionBackend::keep_component_copies`] |
//! | the runner or the automation worker checks the hashes again and runs the scripts | `narsor_shared::component_start` |
//!
//! None of it is part of a pinned environment or a launch spec: a task gets
//! the current files at each start.
//!
//! [`ActiveRuntime::start`]: narsor_protocol::controller::ActiveRuntime::start
//! [`WantedAutomationWorker::start`]: narsor_protocol::controller::WantedAutomationWorker::start
//! [`ExecutionBackend::keep_component_copies`]: crate::backend::ExecutionBackend::keep_component_copies

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use narsor_model::domain::canonical_sha256;
use narsor_model::domain::runtime_catalog::start_manifest_problem;
use narsor_protocol::controller::{
    CatalogueVersionId, ComponentStartManifest, COMPONENT_FILE_GONE_CODE,
};
use narsor_shared::component_start::has_digest;

use narsor_shared::api_error::ClientError;

use crate::controller::{refusal_of, ControllerLink, Interrupt};

/// The files and the `start` script of one component, all of them checked
/// against the manifest. A clone shares the content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentCopy {
    manifest: Arc<ComponentStartManifest>,
    digest: String,
    /// By hash: every one the manifest names.
    content: HashMap<String, Arc<[u8]>>,
}

impl ComponentCopy {
    /// The copy of `manifest` with `content` by hash. The error names what is
    /// missing or is not what the manifest says.
    pub fn new(
        manifest: ComponentStartManifest,
        content: &HashMap<String, Arc<[u8]>>,
    ) -> Result<Self, String> {
        if let Some(problem) = start_manifest_problem(&manifest) {
            return Err(problem);
        }
        let mut own = HashMap::new();
        for sha256 in hashes(&manifest) {
            let bytes = content
                .get(sha256)
                .filter(|bytes| has_digest(bytes, sha256))
                .ok_or_else(|| wrong_file(&manifest, sha256))?;
            own.insert(sha256.to_string(), Arc::clone(bytes));
        }
        Ok(Self {
            digest: canonical_sha256(
                &serde_json::to_value(&manifest).map_err(|error| error.to_string())?,
            ),
            manifest: Arc::new(manifest),
            content: own,
        })
    }

    pub fn manifest(&self) -> &ComponentStartManifest {
        &self.manifest
    }

    /// The identity of the copy: components with the same name, files and
    /// script share one.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The text of the `start` script.
    pub fn script(&self) -> Option<&[u8]> {
        let sha256 = self.manifest.script.as_ref()?;
        Some(&self.content[sha256])
    }

    /// The files: the path below `files/`, whether it is executable, and the
    /// content.
    pub fn files(&self) -> impl Iterator<Item = (&str, bool, &[u8])> {
        self.manifest.files.iter().map(|(path, file)| {
            let content: &[u8] = &self.content[&file.sha256];
            (path.as_str(), file.executable, content)
        })
    }
}

/// What a task's container gets at one start, beside its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchStart {
    /// The catalogue version the components are of; `None` before the first
    /// approval.
    pub version: Option<CatalogueVersionId>,
    /// The components that are both in the task's image and in that version,
    /// in the order their scripts run.
    pub components: Vec<ComponentCopy>,
    /// Whether the task's image is not the one of that version: a script
    /// that fails can then be newer than the image.
    pub image_outdated: bool,
}

/// Why components could not be fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FetchProblem {
    /// The server has a file no more: a new answer names the current ones.
    Gone,
    /// The server refused, or sent another content than it named.
    Refused(String),
}

/// The component files this controller has in memory, by hash.
#[derive(Debug, Default)]
pub(crate) struct ComponentFiles {
    known: Mutex<HashMap<String, Arc<[u8]>>>,
}

impl ComponentFiles {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<[u8]>>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The components of `manifests` with their content.
    pub(crate) async fn fetch<L: ControllerLink>(
        &self,
        link: &L,
        manifests: &[ComponentStartManifest],
    ) -> Result<Result<Vec<ComponentCopy>, FetchProblem>, Interrupt> {
        let mut copies = Vec::with_capacity(manifests.len());
        for manifest in manifests {
            // Before its hashes become part of a request.
            if let Some(problem) = start_manifest_problem(manifest) {
                return Ok(Err(FetchProblem::Refused(problem)));
            }
            let mut content = HashMap::new();
            for sha256 in hashes(manifest) {
                let known = self.lock().get(sha256).cloned();
                let bytes = match known {
                    Some(bytes) => bytes,
                    None => match self.download(link, manifest, sha256).await? {
                        Ok(bytes) => bytes,
                        Err(problem) => return Ok(Err(problem)),
                    },
                };
                content.insert(sha256.to_string(), bytes);
            }
            match ComponentCopy::new(manifest.clone(), &content) {
                Ok(copy) => copies.push(copy),
                Err(problem) => return Ok(Err(FetchProblem::Refused(problem))),
            }
        }
        Ok(Ok(copies))
    }

    async fn download<L: ControllerLink>(
        &self,
        link: &L,
        manifest: &ComponentStartManifest,
        sha256: &str,
    ) -> Result<Result<Arc<[u8]>, FetchProblem>, Interrupt> {
        let answer = link.component_file(sha256).await;
        if matches!(&answer, Err(ClientError::Refused { code, .. }) if code == COMPONENT_FILE_GONE_CODE)
        {
            return Ok(Err(FetchProblem::Gone));
        }
        let bytes: Arc<[u8]> = match refusal_of(answer)? {
            Ok(bytes) => bytes.into(),
            Err(reason) => {
                return Ok(Err(FetchProblem::Refused(format!(
                    "a file of the component '{}' cannot be read: {reason}",
                    manifest.component
                ))))
            }
        };
        if !has_digest(&bytes, sha256) {
            return Ok(Err(FetchProblem::Refused(wrong_file(manifest, sha256))));
        }
        self.lock().insert(sha256.to_string(), Arc::clone(&bytes));
        Ok(Ok(bytes))
    }

    /// Forgets the content that none of `copies` has.
    pub(crate) fn keep_only(&self, copies: &[ComponentCopy]) {
        let used: HashSet<&String> = copies.iter().flat_map(|copy| copy.content.keys()).collect();
        self.lock().retain(|sha256, _| used.contains(sha256));
    }
}

/// Every hash `manifest` names.
fn hashes(manifest: &ComponentStartManifest) -> impl Iterator<Item = &str> {
    let files = manifest.files.values().map(|file| file.sha256.as_str());
    manifest.script.as_deref().into_iter().chain(files)
}

fn wrong_file(manifest: &ComponentStartManifest, sha256: &str) -> String {
    let name = manifest
        .files
        .iter()
        .find(|(_, file)| file.sha256 == sha256)
        .map_or_else(
            || "the 'start' script".to_string(),
            |(path, _)| format!("the file '{path}'"),
        );
    format!(
        "{name} of the component '{}' is not the approved one: its hash is wrong",
        manifest.component
    )
}
