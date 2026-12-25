//! The files and `start` scripts of components in the cluster (KTD11): one
//! immutable ConfigMap per component, which every task Pod and the automation
//! worker's Pod mount read-only.
//!
//! A ConfigMap has flat keys and no executable bit, so its keys are
//! generated and the volume maps them to the paths of
//! `narsor_shared::component_start`; the modes stand in `component.json`.
//! The volume is a `projected` one with ConfigMap sources: admission policies
//! of clusters often refuse a plain `configMap` volume.
//!
//! A ConfigMap has no owner reference. It is named after its content, stays
//! after the last task that used it, and is removed when the active catalogue
//! version does not have it and no Pod that still runs, or will run, mounts
//! it. Kubernetes cannot limit rights by a label or a prefix, so this module
//! does: it lists by the labels and deletes only names with
//! [`NAME_PREFIX`].

use std::collections::{BTreeMap, HashSet};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use narsor_controller_runtime::backend::BackendResult;
use narsor_controller_runtime::component_start::ComponentCopy;
use narsor_protocol::controller::CatalogueVersionId;
use narsor_shared::component_start::{FILES_DIR, MANIFEST_FILE, SCRIPT_FILE};

use super::client::Created;
use super::manifest::{COMPONENT_LABEL, MANAGED_BY};
use super::objects::{ConfigMap, Pod};
use super::watch::encode;
use super::{parse, KubernetesBackend};

/// How the name of every ConfigMap of a component begins.
pub const NAME_PREFIX: &str = "narsor-component-";

/// The component label of these ConfigMaps.
pub const COMPONENT: &str = "component-files";

/// Annotation of a ConfigMap: the name of its component.
const NAME_ANNOTATION: &str = "narsor.dev/component-name";

/// Annotation of a Pod: the number of the catalogue version its components
/// are of.
pub const VERSION_ANNOTATION: &str = "narsor.dev/catalogue-version";

/// Annotation of a Pod: the manifest digest of that version.
const VERSION_DIGEST_ANNOTATION: &str = "narsor.dev/catalogue-manifest-digest";

/// Annotation of a Pod: `<component>=<digest>` of every component it mounts,
/// in the order their scripts run.
pub const COMPONENTS_ANNOTATION: &str = "narsor.dev/component-files";

/// The volume of the components.
const VOLUME: &str = "component-files";

/// Where a container finds the components, one directory each.
const MOUNT: &str = "/var/run/narsor/components";

/// Hex digits of the digest in a name (128 bits).
const NAME_DIGITS: usize = 32;

/// The name of the ConfigMap of `component`.
fn name(component: &ComponentCopy) -> String {
    let digest = component.digest();
    let digits = digest.strip_prefix("sha256:").unwrap_or(digest);
    format!("{NAME_PREFIX}{}", &digits[..NAME_DIGITS.min(digits.len())])
}

/// The content of a component: the generated key, the path in the directory
/// of the component and the bytes.
fn entries(component: &ComponentCopy) -> Vec<(String, String, Vec<u8>)> {
    let manifest = json!(component.manifest()).to_string().into_bytes();
    let mut entries = vec![("manifest".to_string(), MANIFEST_FILE.to_string(), manifest)];
    if let Some(script) = component.script() {
        entries.push(("start".into(), SCRIPT_FILE.into(), script.to_vec()));
    }
    for (index, (path, _, bytes)) in component.files().enumerate() {
        entries.push((
            format!("file-{index}"),
            format!("{FILES_DIR}/{path}"),
            bytes.to_vec(),
        ));
    }
    entries
}

fn config_map(namespace: &str, component: &ComponentCopy) -> Value {
    let data: BTreeMap<String, String> = entries(component)
        .into_iter()
        .map(|(key, _, bytes)| (key, STANDARD.encode(bytes)))
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": name(component),
            "namespace": namespace,
            "labels": { MANAGED_BY.0: MANAGED_BY.1, COMPONENT_LABEL: COMPONENT },
            "annotations": { NAME_ANNOTATION: component.manifest().component },
        },
        "immutable": true,
        "binaryData": data,
    })
}

/// Adds the components to `pod`, whose first container runs them before its
/// work: the volume, its mount, the arguments that name each directory and
/// the annotations that record what the Pod got.
pub(super) fn mount(
    pod: &mut Value,
    version: Option<&CatalogueVersionId>,
    components: &[ComponentCopy],
) {
    if let Some(version) = version {
        let annotations = &mut pod["metadata"]["annotations"];
        annotations[VERSION_ANNOTATION] = version.number.to_string().into();
        annotations[VERSION_DIGEST_ANNOTATION] = version.manifest_digest.clone().into();
    }
    if components.is_empty() {
        return;
    }
    let recorded: Vec<String> = components
        .iter()
        .map(|component| format!("{}={}", component.manifest().component, component.digest()))
        .collect();
    pod["metadata"]["annotations"][COMPONENTS_ANNOTATION] = recorded.join(",").into();
    let sources: Vec<Value> = components
        .iter()
        .enumerate()
        .map(|(index, component)| {
            let items: Vec<Value> = entries(component)
                .into_iter()
                .map(|(key, path, _)| json!({ "key": key, "path": format!("{index}/{path}") }))
                .collect();
            json!({ "configMap": { "name": name(component), "items": items } })
        })
        .collect();
    push(
        &mut pod["spec"]["volumes"],
        json!({ "name": VOLUME, "projected": { "defaultMode": 0o440, "sources": sources } }),
    );
    let container = &mut pod["spec"]["containers"][0];
    push(
        &mut container["volumeMounts"],
        json!({ "name": VOLUME, "mountPath": MOUNT, "readOnly": true }),
    );
    for index in 0..components.len() {
        push(&mut container["args"], "--component-start".into());
        push(&mut container["args"], format!("{MOUNT}/{index}").into());
    }
}

/// Appends `item` to the list `list` of a manifest of this adapter.
pub(super) fn push(list: &mut Value, item: Value) {
    if let Value::Array(items) = list {
        items.push(item);
    }
}

/// The ConfigMaps of components that `pod` still needs: one that ended never
/// starts again.
fn used_by(pod: &Pod) -> impl Iterator<Item = String> + '_ {
    let ended = matches!(
        pod.status.phase.as_deref(),
        Some("Succeeded") | Some("Failed")
    );
    pod.spec
        .volumes
        .iter()
        .filter(move |_| !ended)
        .filter_map(|volume| volume.projected.as_ref())
        .flat_map(|projected| &projected.sources)
        .filter_map(|source| source.config_map.as_ref())
        .map(|config_map| config_map.name.clone())
}

impl KubernetesBackend {
    /// Makes the ConfigMaps of `components` that do not exist yet. The caller
    /// holds `component_changes` until the Pod that names them exists.
    pub(super) async fn create_component_copies(
        &self,
        components: &[ComponentCopy],
    ) -> BackendResult<()> {
        let path = self.client.core_path("configmaps", None);
        for component in components {
            let object = config_map(self.client.namespace(), component);
            // The name tells the content, so one that exists is the same.
            match self.client.create(&path, &object).await? {
                Created::Created(_) | Created::AlreadyExists => {}
            }
        }
        Ok(())
    }

    /// Creates the missing ConfigMaps of `active`, then removes each one that
    /// neither `active` nor a Pod needs.
    pub(super) async fn sync_component_copies(
        &self,
        active: &[ComponentCopy],
    ) -> BackendResult<()> {
        // No Pod is created meanwhile: a ConfigMap could go between the look
        // at the Pods and the creation of one that names it.
        let _changes = self.component_changes.write().await;
        let existing: Vec<ConfigMap> = self
            .list_managed("configmaps", &format!(",{COMPONENT_LABEL}={COMPONENT}"))
            .await?;
        let missing: Vec<ComponentCopy> = active
            .iter()
            .filter(|component| {
                let name = name(component);
                !existing.iter().any(|found| found.metadata.name == name)
            })
            .cloned()
            .collect();
        self.create_component_copies(&missing).await?;

        let active: HashSet<String> = active.iter().map(name).collect();
        let unneeded: Vec<&ConfigMap> = existing
            .iter()
            .filter(|found| {
                let name = &found.metadata.name;
                name.starts_with(NAME_PREFIX) && !active.contains(name)
            })
            .collect();
        if unneeded.is_empty() {
            return Ok(());
        }
        let pods: Vec<Pod> = self.list_managed("pods", "").await?;
        let used: HashSet<String> = pods.iter().flat_map(used_by).collect();
        for found in unneeded {
            if used.contains(&found.metadata.name) {
                continue;
            }
            let path = self
                .client
                .core_path("configmaps", Some(&found.metadata.name));
            self.client.delete(&path, &found.metadata.uid).await?;
        }
        Ok(())
    }

    /// The objects of the kind `plural` with the managed-by label and `more`
    /// of a label selector.
    pub(super) async fn list_managed<T: serde::de::DeserializeOwned>(
        &self,
        plural: &str,
        more: &str,
    ) -> BackendResult<Vec<T>> {
        let path = format!(
            "{}?labelSelector={}",
            self.client.core_path(plural, None),
            encode(&format!("{}={}{more}", MANAGED_BY.0, MANAGED_BY.1))
        );
        let mut list = self.client.list(&path).await?;
        Ok(parse::<Option<Vec<T>>>(plural, list["items"].take())?.unwrap_or_default())
    }
}
