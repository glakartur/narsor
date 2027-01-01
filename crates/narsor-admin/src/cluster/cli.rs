//! [`Cluster`] through the `helm` and `kubectl` command-line tools, with
//! the administrator's kubeconfig. Secrets go to `kubectl` on stdin, never
//! in argv.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    Acceptance, Acceptances, Cluster, Deployment, DryRun, Identity, Pvc, RegistryEntry, Release,
    CREATED_BY, CREATED_BY_LABEL, GATEWAY_STATE_CONFIGMAP, REGISTRY_ACCEPTED_ANNOTATION_PREFIX,
    REGISTRY_CONFIGMAP, REGISTRY_MODE_ANNOTATION_PREFIX,
};
use crate::config::{AdminConfig, NamespaceMode};
use crate::probe_pod::PROBE_LABEL;
use crate::{AdminError, Result};

/// How often an ending Pod is read.
const POD_POLL: Duration = Duration::from_secs(2);
/// The most of a Pod's log that is read.
const POD_LOG_LIMIT: &str = "--limit-bytes=1048576";
/// How long one read of a Pod may take, so that the wait for it ends.
const POD_READ_TIMEOUT: &str = "--request-timeout=20s";
/// How long a Pod's deletion may take: on a node that does not answer it
/// never ends.
const POD_DELETE_TIMEOUT: &str = "--timeout=30s";
/// The oldest Helm this tool works with (OCI charts without a flag).
const MIN_HELM: (u64, u64) = (3, 8);
/// The internal port of the server Service when the values name none.
const DEFAULT_INTERNAL_PORT: u64 = 8081;
/// The label selector of the task Pods and task Secrets the controller
/// makes.
const TASK_OBJECT_SELECTOR: &str = "app.kubernetes.io/managed-by=narsor";
/// The label selectors of the PVCs Narsor makes: the chart's and the
/// controller's task storage.
const NARSOR_PVC_SELECTORS: [&str; 2] = [
    "app.kubernetes.io/part-of=narsor",
    "app.kubernetes.io/managed-by=narsor",
];

/// The arguments of `helm upgrade` for one instance. Never
/// `--reuse-values`: the admin configuration is the source of truth.
#[allow(clippy::too_many_arguments)]
pub fn helm_upgrade_args(
    release: &str,
    chart: &str,
    version: Option<&str>,
    values_file: &Path,
    description: &str,
    install: bool,
    namespace: &str,
    context: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["upgrade".to_string()];
    if install {
        args.push("--install".to_string());
    }
    args.extend([
        release.to_string(),
        chart.to_string(),
        "--namespace".to_string(),
        namespace.to_string(),
        "-f".to_string(),
        values_file.display().to_string(),
        "--description".to_string(),
        description.to_string(),
    ]);
    if let Some(version) = version {
        args.extend(["--version".to_string(), version.to_string()]);
    }
    if let Some(context) = context {
        args.extend(["--kube-context".to_string(), context.to_string()]);
    }
    args
}

/// The arguments of `helm template` for one instance.
pub fn helm_template_args(
    release: &str,
    chart: &str,
    version: Option<&str>,
    values_file: &Path,
    namespace: &str,
) -> Vec<String> {
    let mut args = [
        "template",
        release,
        chart,
        "--namespace",
        namespace,
        "-f",
        &values_file.display().to_string(),
    ]
    .map(str::to_string)
    .to_vec();
    if let Some(version) = version {
        args.extend(["--version".to_string(), version.to_string()]);
    }
    args
}

/// The arguments of a server-side dry-run create, from stdin, as `user`.
pub fn dry_run_create_args(namespace: &str, user: &str) -> Vec<String> {
    [
        "create",
        "-n",
        namespace,
        "-f",
        "-",
        "--dry-run=server",
        &format!("--as={user}"),
    ]
    .map(str::to_string)
    .to_vec()
}

/// The arguments of a server-side dry-run delete as `identity`.
pub fn dry_run_delete_args(
    namespace: &str,
    kind: &str,
    name: &str,
    identity: &Identity,
) -> Vec<String> {
    let mut args = [
        "delete",
        kind,
        name,
        "-n",
        namespace,
        "--dry-run=server",
        &format!("--as={}", identity.user),
    ]
    .map(str::to_string)
    .to_vec();
    args.extend(
        identity
            .groups
            .iter()
            .map(|group| format!("--as-group={group}")),
    );
    args
}

/// The arguments of `kubectl auth can-i` as `user`.
pub fn can_i_args(namespace: &str, verb: &str, resource: &str, user: &str) -> Vec<String> {
    [
        "auth",
        "can-i",
        verb,
        resource,
        "-n",
        namespace,
        &format!("--as={user}"),
    ]
    .map(str::to_string)
    .to_vec()
}

/// Why `pod` has not ended, or failed: the node or scheduler's reason, else
/// its phase.
pub fn pod_reason(pod: &Value) -> String {
    let status = &pod["status"];
    let waiting = &status["containerStatuses"][0]["state"]["waiting"];
    let unscheduled = status["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|condition| condition["type"] == "PodScheduled" && condition["status"] == "False")
        .unwrap_or(&Value::Null);
    [status, waiting, unscheduled]
        .into_iter()
        .find_map(|source| {
            let parts: Vec<&str> = ["reason", "message"]
                .iter()
                .filter_map(|key| source[*key].as_str())
                .collect();
            (!parts.is_empty()).then(|| parts.join(": "))
        })
        .unwrap_or_else(|| {
            format!(
                "its phase is {}",
                status["phase"].as_str().unwrap_or("unknown")
            )
        })
}

/// The objects of a multi-document YAML stream; empty documents are
/// skipped.
pub fn yaml_documents(text: &str) -> Result<Vec<Value>> {
    let mut documents = Vec::new();
    for document in serde_yaml::Deserializer::from_str(text) {
        let value = Value::deserialize(document)
            .map_err(|error| AdminError::Cluster(format!("helm template: {error}")))?;
        if value.is_object() {
            documents.push(value);
        }
    }
    Ok(documents)
}

/// The local port of the first line `kubectl port-forward` prints
/// (`Forwarding from 127.0.0.1:41234 -> 8081`).
pub fn parse_forward_port(line: &str) -> Option<u16> {
    let rest = line.trim().strip_prefix("Forwarding from ")?;
    let (local, _) = rest.split_once(" ->")?;
    local.rsplit_once(':')?.1.parse().ok()
}

/// The cluster as the administrator's `helm` and `kubectl` see it.
pub struct CliCluster {
    context: Option<String>,
    system_namespace: String,
    chart: String,
    chart_version: Option<String>,
    internal_port: u64,
}

impl CliCluster {
    /// Checks that `helm` (≥ 3.8) and `kubectl` run.
    pub fn new(config: &AdminConfig) -> Result<Self> {
        let version = run_tool(
            Command::new("helm").args(["version", "--template", "{{.Version}}"]),
            None,
        )
        .map_err(|error| missing_tool("helm", error))?;
        if helm_version(&version).is_none_or(|found| found < MIN_HELM) {
            return Err(AdminError::Cluster(format!(
                "helm {} or newer is needed, but {} was found",
                format_args!("{}.{}", MIN_HELM.0, MIN_HELM.1),
                version.trim()
            )));
        }
        run_tool(
            Command::new("kubectl").args(["version", "--client", "-o", "json"]),
            None,
        )
        .map_err(|error| missing_tool("kubectl", error))?;
        let internal_port = config.values["server"]["internalPort"]
            .as_u64()
            .unwrap_or(DEFAULT_INTERNAL_PORT);
        Ok(Self {
            context: config.kube_context.clone(),
            system_namespace: config.system_namespace.clone(),
            chart: config.chart.clone(),
            chart_version: config.chart_version.clone(),
            internal_port,
        })
    }

    fn helm(&self, args: &[&str]) -> Result<String> {
        let mut command = Command::new("helm");
        command.args(args);
        if let Some(context) = &self.context {
            command.args(["--kube-context", context]);
        }
        run_tool(&mut command, None)
    }

    fn kubectl_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("kubectl");
        if let Some(context) = &self.context {
            command.args(["--context", context]);
        }
        command.args(args);
        command
    }

    fn kubectl(&self, args: &[&str]) -> Result<String> {
        run_tool(&mut self.kubectl_command(args), None)
    }

    /// `kubectl <args>` with `input` on stdin (manifests, secrets).
    fn kubectl_stdin(&self, args: &[&str], input: &str) -> Result<String> {
        run_tool(&mut self.kubectl_command(args), Some(input))
    }

    fn kubectl_args(&self, args: &[String]) -> Command {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.kubectl_command(&args)
    }

    fn get_json(&self, namespace: &str, kind: &str, name: &str) -> Result<Option<Value>> {
        self.get_object(Some(namespace), kind, name)
    }

    fn get_object(&self, namespace: Option<&str>, kind: &str, name: &str) -> Result<Option<Value>> {
        self.get_object_with(namespace, kind, name, &[])
    }

    /// [`Self::get_object`] with more `kubectl` options.
    fn get_object_with(
        &self,
        namespace: Option<&str>,
        kind: &str,
        name: &str,
        options: &[&str],
    ) -> Result<Option<Value>> {
        let mut args = vec!["get", kind, name, "--ignore-not-found", "-o", "json"];
        args.extend(options);
        if let Some(namespace) = namespace {
            args.extend(["-n", namespace]);
        }
        let text = self.kubectl(&args)?;
        if text.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| AdminError::Cluster(format!("kubectl get {kind} {name}: {error}")))
    }

    fn exists(&self, namespace: &str, kind: &str, name: &str) -> Result<bool> {
        let text = self.kubectl(&[
            "get",
            kind,
            name,
            "-n",
            namespace,
            "--ignore-not-found",
            "-o",
            "name",
        ])?;
        Ok(!text.trim().is_empty())
    }

    /// Creates `manifest`; an object that already exists is left alone.
    fn create(&self, manifest: &Value) -> Result<bool> {
        match self.kubectl_stdin(&["create", "-f", "-"], &manifest.to_string()) {
            Ok(_) => Ok(true),
            Err(AdminError::Cluster(message)) if message.contains("AlreadyExists") => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Deletes the Pods that `target` selects and waits until they are gone.
    fn delete_pods(&self, namespace: &str, target: &[&str]) -> Result<()> {
        let mut args = vec![
            "delete",
            "pod",
            "-n",
            namespace,
            "--ignore-not-found",
            "--wait=true",
            POD_DELETE_TIMEOUT,
        ];
        args.extend(target);
        self.kubectl(&args).map(|_| ())
    }

    fn ensure_registry(&self) -> Result<()> {
        if self.exists(&self.system_namespace, "configmap", REGISTRY_CONFIGMAP)? {
            return Ok(());
        }
        self.create(&json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": REGISTRY_CONFIGMAP,
                "namespace": self.system_namespace,
                "labels": {"app.kubernetes.io/part-of": "narsor", CREATED_BY_LABEL: CREATED_BY},
            },
            "data": {},
        }))
        .map(|_| ())
    }

    fn patch_registry(&self, patch: Value) -> Result<()> {
        self.ensure_registry()?;
        self.kubectl(&[
            "patch",
            "configmap",
            REGISTRY_CONFIGMAP,
            "-n",
            &self.system_namespace,
            "--type",
            "merge",
            "-p",
            &patch.to_string(),
        ])
        .map(|_| ())
    }
}

/// The `(major, minor)` of `v3.16.4`.
fn helm_version(text: &str) -> Option<(u64, u64)> {
    let mut parts = text.trim().trim_start_matches('v').split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn missing_tool(tool: &str, error: AdminError) -> AdminError {
    AdminError::Cluster(format!(
        "{tool} does not run ({error}); install {tool} and put it on PATH \
         (https://helm.sh/docs/intro/install/, https://kubernetes.io/docs/tasks/tools/)"
    ))
}

/// Runs a tool and returns its stdout, or its stderr as the error.
fn run_tool(command: &mut Command, input: Option<&str>) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = run_tool_output(command, input)?;
    if !output.status.success() {
        return Err(AdminError::Cluster(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs a tool and returns its output, whatever its exit status.
fn run_tool_output(command: &mut Command, input: Option<&str>) -> Result<std::process::Output> {
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| AdminError::Cluster(format!("cannot start {program}: {error}")))?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(input.as_bytes())
            .map_err(|error| AdminError::Cluster(format!("{program}: {error}")))?;
    }
    child
        .wait_with_output()
        .map_err(|error| AdminError::Cluster(format!("{program}: {error}")))
}

/// The answer of a dry-run: refused when the tool failed, with its stderr.
fn dry_run_answer(output: std::process::Output) -> DryRun {
    if output.status.success() {
        DryRun::Accepted
    } else {
        DryRun::Refused(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// A `0600` file with `values`, deleted on drop.
struct ValuesFile(PathBuf);

impl ValuesFile {
    fn write(values: &Value) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("narsor-admin-{}.json", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| {
                AdminError::Failed(format!("cannot write {}: {error}", path.display()))
            })?;
        file.write_all(values.to_string().as_bytes())
            .map_err(|error| {
                AdminError::Failed(format!("cannot write {}: {error}", path.display()))
            })?;
        Ok(Self(path))
    }
}

impl Drop for ValuesFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn registry_mode_annotation(user: &str) -> String {
    format!("{REGISTRY_MODE_ANNOTATION_PREFIX}{user}")
}

fn registry_accepted_annotation(user: &str) -> String {
    format!("{REGISTRY_ACCEPTED_ANNOTATION_PREFIX}{user}")
}

/// The value of the accepted-outcomes annotation, `None` to remove it.
fn accepted_annotation_value(accepted: &Acceptances) -> Option<String> {
    let values: BTreeMap<&String, Value> = accepted
        .iter()
        .map(|(outcome, acceptance)| (outcome, acceptance.to_value()))
        .collect();
    (!values.is_empty()).then(|| json!(values).to_string())
}

/// The entries of the registry ConfigMap. The gateway reads only `data`
/// (user → namespace); the rest of an entry lives in annotations. A user
/// without a mode annotation (written before namespace modes existed) is
/// in `create` mode; one without accepted outcomes (or with an unreadable
/// list) accepts nothing, and an unreadable outcome of the list is not
/// accepted.
pub fn registry_entries(configmap: &Value) -> BTreeMap<String, RegistryEntry> {
    let annotations = string_map(&configmap["metadata"]["annotations"]);
    string_map(&configmap["data"])
        .into_iter()
        .map(|(user, namespace)| {
            let mode = match annotations
                .get(&registry_mode_annotation(&user))
                .map(String::as_str)
            {
                Some("existing") => NamespaceMode::Existing,
                _ => NamespaceMode::Create,
            };
            let accepted = annotations
                .get(&registry_accepted_annotation(&user))
                .and_then(|text| serde_json::from_str::<BTreeMap<String, Value>>(text).ok())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(outcome, value)| Some((outcome, Acceptance::from_value(&value)?)))
                .collect();
            (
                user,
                RegistryEntry {
                    namespace,
                    mode,
                    accepted,
                },
            )
        })
        .collect()
}

fn string_map(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

impl Cluster for CliCluster {
    fn release(&self, release: &str) -> Result<Option<Release>> {
        match self.helm(&[
            "status",
            release,
            "-n",
            &self.system_namespace,
            "-o",
            "json",
        ]) {
            Ok(text) => {
                let status: Value = serde_json::from_str(&text)
                    .map_err(|error| AdminError::Cluster(format!("helm status: {error}")))?;
                Ok(Some(Release {
                    status: status["info"]["status"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    description: status["info"]["description"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                }))
            }
            Err(AdminError::Cluster(message)) if message.contains("not found") => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn release_values(&self, release: &str) -> Result<Value> {
        let text = self.helm(&[
            "get",
            "values",
            release,
            "-n",
            &self.system_namespace,
            "-o",
            "json",
        ])?;
        serde_json::from_str(&text)
            .map_err(|error| AdminError::Cluster(format!("helm get values: {error}")))
    }

    fn helm_upgrade(
        &self,
        release: &str,
        values: &Value,
        description: &str,
        install: bool,
    ) -> Result<()> {
        let file = ValuesFile::write(values)?;
        let args = helm_upgrade_args(
            release,
            &self.chart,
            self.chart_version.as_deref(),
            &file.0,
            description,
            install,
            &self.system_namespace,
            None,
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.helm(&args).map(|_| ())
    }

    fn helm_upgrade_gateway(
        &self,
        gateway: &crate::config::GatewayRelease,
        image: &str,
        description: &str,
    ) -> Result<()> {
        let image = format!("image={image}");
        let mut args = vec![
            "upgrade",
            &gateway.release,
            &gateway.chart,
            "--namespace",
            &self.system_namespace,
            "--reuse-values",
            "--set-string",
            &image,
            "--description",
            description,
        ];
        if let Some(version) = &gateway.chart_version {
            args.extend(["--version", version]);
        }
        self.helm(&args).map(|_| ())
    }

    fn helm_uninstall(&self, release: &str) -> Result<()> {
        self.helm(&["uninstall", release, "-n", &self.system_namespace, "--wait"])
            .map(|_| ())
    }

    fn ensure_namespace(
        &self,
        namespace: &str,
        labels: &BTreeMap<String, String>,
        annotations: &BTreeMap<String, String>,
    ) -> Result<()> {
        let namespace = json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": {
                "name": namespace,
                "labels": labels,
                "annotations": annotations,
            },
        });
        self.kubectl_stdin(&["apply", "-f", "-"], &namespace.to_string())
            .map(|_| ())
    }

    fn apply_manifests(&self, namespace: &str, dir: &Path) -> Result<()> {
        let dir = dir.display().to_string();
        self.kubectl(&["apply", "-n", namespace, "-f", &dir])
            .map(|_| ())
    }

    fn namespace_labels(&self, namespace: &str) -> Result<Option<BTreeMap<String, String>>> {
        let text = self.kubectl(&[
            "get",
            "namespace",
            namespace,
            "--ignore-not-found",
            "-o",
            "json",
        ])?;
        if text.trim().is_empty() {
            return Ok(None);
        }
        let object: Value = serde_json::from_str(&text)
            .map_err(|error| AdminError::Cluster(format!("kubectl get namespace: {error}")))?;
        Ok(Some(string_map(&object["metadata"]["labels"])))
    }

    fn secret_labels(
        &self,
        namespace: &str,
        secret: &str,
    ) -> Result<Option<BTreeMap<String, String>>> {
        // Only the metadata: the value is not read here.
        if !self.exists(namespace, "secret", secret)? {
            return Ok(None);
        }
        let text = self.kubectl(&[
            "get",
            "secret",
            secret,
            "-n",
            namespace,
            "-o",
            "jsonpath={.metadata.labels}",
        ])?;
        let labels: Value = if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&text)
                .map_err(|error| AdminError::Cluster(format!("kubectl get secret: {error}")))?
        };
        Ok(Some(string_map(&labels)))
    }

    fn create_secret_if_absent(
        &self,
        namespace: &str,
        secret: &str,
        key: &str,
        value: &str,
    ) -> Result<bool> {
        if self.exists(namespace, "secret", secret)? {
            return Ok(false);
        }
        self.create(&json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "type": "Opaque",
            "metadata": {
                "name": secret,
                "namespace": namespace,
                "labels": {"app.kubernetes.io/part-of": "narsor", CREATED_BY_LABEL: CREATED_BY},
            },
            "stringData": { key: value },
        }))
    }

    fn read_secret(&self, namespace: &str, secret: &str, key: &str) -> Result<Option<String>> {
        let template =
            format!("{{{{with index .data \"{key}\"}}}}{{{{. | base64decode}}}}{{{{end}}}}");
        let text = self.kubectl(&[
            "get",
            "secret",
            secret,
            "-n",
            namespace,
            "--ignore-not-found",
            "-o",
            &format!("go-template={template}"),
        ])?;
        let value = text.trim();
        Ok((!value.is_empty()).then(|| value.to_string()))
    }

    fn deployment(&self, namespace: &str, name: &str) -> Result<Option<Deployment>> {
        Ok(self
            .get_json(namespace, "deployment", name)?
            .map(|d| Deployment {
                replicas: d["spec"]["replicas"].as_i64().unwrap_or(1) as i32,
                annotations: string_map(&d["metadata"]["annotations"]),
                images: d["spec"]["template"]["spec"]["containers"]
                    .as_array()
                    .map(|containers| {
                        containers
                            .iter()
                            .filter_map(|c| c["image"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
            }))
    }

    fn rollout_status(&self, namespace: &str, name: &str, timeout: Duration) -> Result<()> {
        self.kubectl(&[
            "rollout",
            "status",
            &format!("deployment/{name}"),
            "-n",
            namespace,
            &format!("--timeout={}s", timeout.as_secs().max(1)),
        ])
        .map(|_| ())
    }

    fn data_summary(&self, namespace: &str) -> Result<Vec<String>> {
        let text = self.kubectl(&["get", "pvc,secret", "-n", namespace, "-o", "json"])?;
        let list: Value = serde_json::from_str(&text)
            .map_err(|error| AdminError::Cluster(format!("kubectl get: {error}")))?;
        Ok(list["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                let name = item["metadata"]["name"].as_str().unwrap_or_default();
                match item["kind"].as_str() {
                    Some("PersistentVolumeClaim") => format!(
                        "PVC {name} ({})",
                        item["spec"]["resources"]["requests"]["storage"]
                            .as_str()
                            .unwrap_or("?")
                    ),
                    _ => format!("Secret {name}"),
                }
            })
            .collect())
    }

    fn delete_namespace(&self, namespace: &str) -> Result<()> {
        self.kubectl(&[
            "delete",
            "namespace",
            namespace,
            "--ignore-not-found",
            "--wait=true",
        ])
        .map(|_| ())
    }

    fn narsor_pvcs(&self, namespace: &str) -> Result<Vec<Pvc>> {
        let mut pvcs: Vec<Pvc> = Vec::new();
        for selector in NARSOR_PVC_SELECTORS {
            let text =
                self.kubectl(&["get", "pvc", "-n", namespace, "-l", selector, "-o", "json"])?;
            let list: Value = serde_json::from_str(&text)
                .map_err(|error| AdminError::Cluster(format!("kubectl get pvc: {error}")))?;
            for item in list["items"].as_array().into_iter().flatten() {
                let name = item["metadata"]["name"].as_str().unwrap_or_default();
                if pvcs.iter().all(|pvc| pvc.name != name) {
                    pvcs.push(Pvc {
                        name: name.to_string(),
                        size: item["spec"]["resources"]["requests"]["storage"]
                            .as_str()
                            .unwrap_or("?")
                            .to_string(),
                    });
                }
            }
        }
        Ok(pvcs)
    }

    fn delete_pvcs(&self, namespace: &str, pvcs: &[String]) -> Result<()> {
        if pvcs.is_empty() {
            return Ok(());
        }
        // The kubernetes.io/pvc-protection finalizer holds a claim until no
        // Pod uses it: do not wait for it.
        let mut args = vec![
            "delete",
            "pvc",
            "-n",
            namespace,
            "--ignore-not-found",
            "--wait=false",
        ];
        args.extend(pvcs.iter().map(String::as_str));
        self.kubectl(&args).map(|_| ())
    }

    fn registry(&self) -> Result<BTreeMap<String, RegistryEntry>> {
        Ok(self
            .get_json(&self.system_namespace, "configmap", REGISTRY_CONFIGMAP)?
            .map(|map| registry_entries(&map))
            .unwrap_or_default())
    }

    fn registry_set(&self, user: &str, entry: &RegistryEntry) -> Result<()> {
        let mode = match entry.mode {
            NamespaceMode::Create => "create",
            NamespaceMode::Existing => "existing",
        };
        let accepted = accepted_annotation_value(&entry.accepted);
        self.patch_registry(json!({
            "metadata": {"annotations": {
                registry_mode_annotation(user): mode,
                registry_accepted_annotation(user): accepted,
            }},
            "data": {user: entry.namespace},
        }))
    }

    fn registry_remove(&self, user: &str) -> Result<()> {
        self.patch_registry(json!({
            "metadata": {"annotations": {
                registry_mode_annotation(user): null,
                registry_accepted_annotation(user): null,
            }},
            "data": {user: null},
        }))
    }

    fn internal_get(
        &self,
        namespace: &str,
        path: &str,
        bearer: &str,
    ) -> Result<Option<(u16, String)>> {
        let mut child = self
            .kubectl_command(&[
                "port-forward",
                "-n",
                namespace,
                "service/narsor-server",
                &format!(":{}", self.internal_port),
                "--address",
                "127.0.0.1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| AdminError::Cluster(format!("cannot start kubectl: {error}")))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        // Keep reading after the first line: kubectl writes a line per
        // connection, and a closed pipe would end it mid-request.
        std::thread::spawn(move || {
            let mut lines = BufReader::new(stdout).lines();
            let first = lines.next().and_then(|line| line.ok()).unwrap_or_default();
            let _ = sender.send(first);
            for _ in lines {}
        });
        let port = receiver
            .recv_timeout(Duration::from_secs(15))
            .ok()
            .and_then(|line| parse_forward_port(&line));
        let result = match port {
            // No ready endpoint (asleep, starting): nothing to ask.
            None => Ok(None),
            Some(port) => reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .and_then(|client| {
                    client
                        .get(format!("http://127.0.0.1:{port}{path}"))
                        .bearer_auth(bearer)
                        .send()
                })
                .and_then(|response| {
                    let status = response.status().as_u16();
                    response.text().map(|body| Some((status, body)))
                })
                .map_err(|error| {
                    AdminError::Cluster(format!("GET {path} in {namespace}: {error}"))
                }),
        };
        let _ = child.kill();
        let _ = child.wait();
        result
    }

    fn gateway_state(&self, namespace: &str) -> Result<BTreeMap<String, String>> {
        Ok(self
            .get_json(namespace, "configmap", GATEWAY_STATE_CONFIGMAP)?
            .map(|map| string_map(&map["data"]))
            .unwrap_or_default())
    }

    fn delete_task_objects(&self, namespace: &str) -> Result<()> {
        self.kubectl(&[
            "delete",
            "pod,secret",
            "-n",
            namespace,
            "-l",
            TASK_OBJECT_SELECTOR,
            "--ignore-not-found",
            "--wait=true",
        ])
        .map(|_| ())
    }

    fn delete_created_secrets(&self, namespace: &str) -> Result<()> {
        let selector = format!("{CREATED_BY_LABEL}={CREATED_BY}");
        self.kubectl(&[
            "delete",
            "secret",
            "-n",
            namespace,
            "-l",
            &selector,
            "--ignore-not-found",
        ])
        .map(|_| ())
    }

    fn render_chart(&self, release: &str, values: &Value) -> Result<Vec<Value>> {
        let file = ValuesFile::write(values)?;
        let args = helm_template_args(
            release,
            &self.chart,
            self.chart_version.as_deref(),
            &file.0,
            &self.system_namespace,
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        yaml_documents(&self.helm(&args)?)
    }

    fn object(&self, namespace: Option<&str>, kind: &str, name: &str) -> Result<Option<Value>> {
        self.get_object(namespace, kind, name)
    }

    fn objects(&self, namespace: &str, kind: &str) -> Result<Vec<Value>> {
        let text = self.kubectl(&["get", kind, "-n", namespace, "-o", "json"])?;
        let list: Value = serde_json::from_str(&text)
            .map_err(|error| AdminError::Cluster(format!("kubectl get {kind}: {error}")))?;
        Ok(list["items"].as_array().cloned().unwrap_or_default())
    }

    fn can_i(&self, namespace: &str, verb: &str, resource: &str, user: &str) -> Result<bool> {
        // Exit status 1 with "no" is an answer, not a failure.
        let output = run_tool_output(
            &mut self.kubectl_args(&can_i_args(namespace, verb, resource, user)),
            None,
        )?;
        match String::from_utf8_lossy(&output.stdout).trim() {
            "yes" => Ok(true),
            "no" => Ok(false),
            _ => Err(AdminError::Cluster(format!(
                "kubectl auth can-i failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }

    fn dry_run_create(&self, namespace: &str, manifest: &Value, user: &str) -> Result<DryRun> {
        let output = run_tool_output(
            &mut self.kubectl_args(&dry_run_create_args(namespace, user)),
            Some(&manifest.to_string()),
        )?;
        Ok(dry_run_answer(output))
    }

    fn dry_run_delete(
        &self,
        namespace: &str,
        kind: &str,
        name: &str,
        identity: &Identity,
    ) -> Result<DryRun> {
        let output = run_tool_output(
            &mut self.kubectl_args(&dry_run_delete_args(namespace, kind, name, identity)),
            None,
        )?;
        Ok(dry_run_answer(output))
    }

    fn create_pod(&self, manifest: &Value) -> Result<()> {
        self.kubectl_stdin(&["create", "-f", "-"], &manifest.to_string())
            .map(|_| ())
    }

    fn finished_pod_log(&self, namespace: &str, name: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let pod = self
                .get_object_with(Some(namespace), "pod", name, &[POD_READ_TIMEOUT])?
                .ok_or_else(|| {
                    AdminError::Cluster(format!("the Pod {name} was deleted before it ended"))
                })?;
            let phase = pod["status"]["phase"].as_str().unwrap_or_default();
            if matches!(phase, "Succeeded" | "Failed") {
                let log = self.kubectl(&[
                    "logs",
                    name,
                    "-n",
                    namespace,
                    POD_LOG_LIMIT,
                    POD_READ_TIMEOUT,
                ]);
                // A Pod that its node stopped or never started has no log.
                return match log {
                    Ok(log) if phase == "Succeeded" || !log.trim().is_empty() => Ok(log),
                    Err(error) if phase == "Succeeded" => Err(error),
                    _ => Err(AdminError::Cluster(format!(
                        "the Pod {name} failed: {}",
                        pod_reason(&pod)
                    ))),
                };
            }
            if Instant::now() + POD_POLL > deadline {
                return Err(AdminError::Cluster(format!(
                    "the Pod {name} did not end in {}s: {}",
                    timeout.as_secs(),
                    pod_reason(&pod)
                )));
            }
            std::thread::sleep(POD_POLL);
        }
    }

    fn delete_pod(&self, namespace: &str, name: &str) -> Result<()> {
        self.delete_pods(namespace, &[name])
    }

    fn delete_probe_pods(&self, namespace: &str) -> Result<()> {
        self.delete_pods(namespace, &["-l", PROBE_LABEL])
    }
}

#[cfg(test)]
mod tests {
    use super::super::AcceptedState;
    use super::*;

    fn joined(args: &[String]) -> String {
        args.join(" ")
    }

    #[test]
    fn helm_upgrade_args_table() {
        let file = Path::new("/tmp/values.json");
        let add = helm_upgrade_args(
            "narsor-u-alice",
            "oci://r.example/charts/narsor-instance",
            None,
            file,
            "narsor 1.4.0",
            true,
            "narsor-system",
            None,
        );
        let text = joined(&add);
        assert!(text.contains("upgrade --install narsor-u-alice"), "{text}");
        assert!(text.contains("--namespace narsor-system"), "{text}");
        assert!(text.contains("-f /tmp/values.json"), "{text}");
        let at = add
            .iter()
            .position(|a| a == "--description")
            .expect("--description");
        assert_eq!(add[at + 1], "narsor 1.4.0");
        assert!(
            !text.contains("--version") && !text.contains("--kube-context"),
            "{text}"
        );

        let upgrade = helm_upgrade_args(
            "narsor-u-alice",
            "./chart",
            Some("1.4.0"),
            file,
            "narsor 1.4.0",
            false,
            "narsor-system",
            Some("prod"),
        );
        let text = joined(&upgrade);
        assert!(!text.contains("--install"), "{text}");
        assert!(text.contains("--version 1.4.0"), "{text}");
        assert!(text.contains("--kube-context prod"), "{text}");
        for args in [&add, &upgrade] {
            assert!(!joined(args).contains("--reuse-values"));
        }
    }

    #[test]
    fn registry_entries_without_a_mode_or_acceptance_are_in_create_mode_and_accept_nothing() {
        let configmap = json!({
            "metadata": {"annotations": {
                "narsor.dev/namespace-mode.bob": "existing",
                "narsor.dev/accepted-outcomes.bob":
                    r#"{"no-privileged-pods":"2026-12-12T10:00:00Z"}"#,
            }},
            "data": {"alice": "narsor-u-alice", "bob": "team-ns"},
        });
        let entries = registry_entries(&configmap);
        assert_eq!(
            entries["alice"],
            RegistryEntry {
                namespace: "narsor-u-alice".to_string(),
                mode: NamespaceMode::Create,
                accepted: BTreeMap::new(),
            }
        );
        assert_eq!(
            entries["bob"],
            RegistryEntry {
                namespace: "team-ns".to_string(),
                mode: NamespaceMode::Existing,
                accepted: BTreeMap::from([(
                    "no-privileged-pods".to_string(),
                    Acceptance {
                        at: "2026-12-12T10:00:00Z".to_string(),
                        state: AcceptedState::Unverified,
                    },
                )]),
            }
        );
    }

    #[test]
    fn an_acceptance_keeps_its_state_in_the_registry() {
        let read = |annotation: &str| {
            registry_entries(&json!({
                "metadata": {"annotations": {"narsor.dev/accepted-outcomes.alice": annotation}},
                "data": {"alice": "narsor-u-alice"},
            }))["alice"]
                .accepted
                .clone()
        };
        let accepted: Acceptances = [AcceptedState::Unverified, AcceptedState::NotDelivered]
            .map(|state| {
                let at = "2026-12-16T10:00:00Z".to_string();
                (
                    format!("outcome-{}", state.name()),
                    Acceptance { at, state },
                )
            })
            .into();
        let written = accepted_annotation_value(&accepted).expect("a value");
        assert_eq!(read(&written), accepted);

        // One unreadable outcome does not drop the others; an unknown state
        // is the narrowest one.
        let mixed = read(r#"{"a": 7, "b": {"at": "t", "state": "later"}, "c": "t"}"#);
        assert_eq!(mixed.keys().collect::<Vec<_>>(), ["b", "c"]);
        assert_eq!(mixed["b"].state, AcceptedState::Unverified);
    }

    #[test]
    fn controller_impersonating_kubectl_args_table() {
        let user = "system:serviceaccount:team-ns:narsor-controller";
        for (args, expected) in [
            (
                dry_run_create_args("team-ns", user),
                "create -n team-ns -f - --dry-run=server \
                 --as=system:serviceaccount:team-ns:narsor-controller",
            ),
            (
                dry_run_delete_args(
                    "team-ns",
                    "persistentvolumeclaim",
                    "narsor-controller-state",
                    &Identity::user(user),
                ),
                "delete persistentvolumeclaim narsor-controller-state -n team-ns --dry-run=server \
                 --as=system:serviceaccount:team-ns:narsor-controller",
            ),
            // A group of the owner: a user that claims it.
            (
                dry_run_delete_args(
                    "team-ns",
                    "networkpolicy",
                    "narsor-site-task-egress",
                    &Identity {
                        user: "member".to_string(),
                        groups: vec!["devs".to_string()],
                    },
                ),
                "delete networkpolicy narsor-site-task-egress -n team-ns --dry-run=server \
                 --as=member --as-group=devs",
            ),
            (
                can_i_args("team-ns", "create", "pods", user),
                "auth can-i create pods -n team-ns \
                 --as=system:serviceaccount:team-ns:narsor-controller",
            ),
        ] {
            assert_eq!(joined(&args), expected);
        }
    }

    #[test]
    fn a_pod_that_does_not_end_is_explained() {
        for (status, reason) in [
            (
                json!({"phase": "Pending", "conditions": [
                    {"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                     "message": "0/3 nodes are available"}]}),
                "Unschedulable: 0/3 nodes are available",
            ),
            (
                json!({"phase": "Pending", "containerStatuses": [
                    {"state": {"waiting": {"reason": "ImagePullBackOff"}}}]}),
                "ImagePullBackOff",
            ),
            (
                json!({"phase": "Failed", "reason": "DeadlineExceeded"}),
                "DeadlineExceeded",
            ),
            (json!({"phase": "Running"}), "its phase is Running"),
        ] {
            assert_eq!(pod_reason(&json!({"status": status})), reason);
        }
    }

    #[test]
    fn parse_forward_port_table() {
        for (line, port) in [
            ("Forwarding from 127.0.0.1:41234 -> 8081", Some(41234)),
            ("Forwarding from [::1]:41234 -> 8081", Some(41234)),
            ("error", None),
        ] {
            assert_eq!(parse_forward_port(line), port, "{line}");
        }
    }
}
