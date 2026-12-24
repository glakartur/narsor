//! The identity of what the automation worker runs from: the image, the
//! secrets and host files of the components, their files and their `start`
//! scripts.
//!
//! The controller sends it with the request for the worker's credential; the
//! server makes it of the active catalogue version at each claim and gives a
//! script only to a worker with the same one. Both use this module, so that
//! equal definitions have equal identities.

use narsor_protocol::controller::{
    AutomationWorkerComponent, CatalogueFile, ComponentStartManifest, TaskImageReference,
};

use crate::digest::sha256_hex;
use crate::domain::canonical_sha256;
use crate::domain::runtime_catalog::ComponentStart;

/// The hashes of what a component brings to the start of the worker.
pub fn start_manifest(start: &ComponentStart) -> ComponentStartManifest {
    ComponentStartManifest {
        component: start.component.clone(),
        script: start
            .script
            .as_ref()
            .map(|script| sha256_hex(script.as_bytes())),
        files: start
            .files
            .iter()
            .map(|file| {
                let hashed = CatalogueFile {
                    sha256: sha256_hex(&file.content),
                    executable: file.executable,
                };
                (file.path.clone(), hashed)
            })
            .collect(),
    }
}

/// The identity of a worker that runs `image`, hands `components` to the
/// scripts and starts with `start`. The order of the components counts: their
/// `start` scripts run in it.
pub fn worker_definition(
    image: &TaskImageReference,
    components: &[AutomationWorkerComponent],
    start: &[ComponentStartManifest],
) -> String {
    canonical_sha256(&serde_json::json!({
        "image": image,
        "components": components,
        "start": start,
    }))
}
