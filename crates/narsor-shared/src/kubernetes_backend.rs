//! The Kubernetes backend configuration (`backend.yaml`) and its rules.
//!
//! The controller only parses it: a value the rules call a problem still
//! reaches the cluster, whose admission policy and Pod security context are
//! what enforce it. [`config_problems`] is the rules' one entry point for an
//! operator check such as `narsor-admin doctor`.

use serde::{Deserialize, Serialize};

use crate::claude_profile::is_secret_key;
use crate::dns_name::{is_dns_label, is_dns_subdomain};

/// What the operator configures for a Kubernetes backend.
///
/// ```yaml
/// storage_class: narsor-delete
/// storage_mib: 10240
/// workload_service_account: narsor-task
/// default_task_resources:
///   limits: { cpu_millicores: 1000, memory_mib: 2048 }
///   requests: { cpu_millicores: 250, memory_mib: 1024 }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KubernetesBackendConfig {
    /// Namespace of the task objects; `None` uses the controller's own
    /// (in-cluster) namespace or the one given on the command line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Storage class of every task PVC. It must delete the backing volume
    /// with the claim (`reclaimPolicy: Delete`): archive promises the
    /// storage is gone (R34, KTD2).
    pub storage_class: String,
    /// Size of a task PVC, in MiB.
    #[serde(default = "default_storage_mib")]
    pub storage_mib: u64,
    /// The zero-RBAC service account every task Pod runs as.
    #[serde(default = "default_service_account")]
    pub workload_service_account: String,
    /// UID the runner runs as (non-root).
    #[serde(default = "default_id")]
    pub run_as_user: u32,
    /// GID the runner runs as.
    #[serde(default = "default_id")]
    pub run_as_group: u32,
    /// Group owning the mounted volumes, so the non-root runner can write
    /// its storage and read its secrets.
    #[serde(default = "default_id")]
    pub fs_group: u32,
    /// Optional dedicated Claude Code profile Secret, mounted read-only into
    /// every Claude Code runner as one directory: each key is a file of
    /// Claude's configuration directory, named like the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_profile_secret: Option<String>,
    /// How long a Pod may stay Pending (an image that never pulls, a
    /// launch Secret that never arrived) before it counts as dead.
    #[serde(default = "default_start_timeout")]
    pub start_timeout_secs: u64,
    /// The Narsor runtime bundle every task Pod materializes, by digest
    /// (`repository[:tag]@sha256:…`), for an install without Helm. The
    /// controller's `NARSOR_RUNTIME_BUNDLE` (which Helm renders from
    /// `images.runtime` at every upgrade) wins over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_bundle: Option<String>,
    /// The one Secret of the task namespace a task's credentials come from:
    /// every secret a task declares is the key of its name, mounted as an
    /// optional item, so a missing key is the runner's report, not a Pod
    /// that never starts.
    #[serde(default = "default_task_secret")]
    pub task_secret: String,
    /// What a task gets when its owner asks for no resources: its limits.
    /// Its requests, when set, are the requests of every task, capped at the
    /// task's limits.
    #[serde(default = "default_task_resources")]
    pub default_task_resources: ResourceSettings,
    /// The most one task may ask for (its limits); not set: the default
    /// limits. Always flat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_task_resources: Option<TaskResourceSettings>,
    /// Resources of an automation worker Pod and its `runtime-bundle` init
    /// container; not set: `default_task_resources`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_worker_resources: Option<ResourceSettings>,
    /// Resources of a reader Pod; not set: 250m CPU and 512Mi, requests
    /// equal to limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_resources: Option<ResourceSettings>,
    /// Resources of each of the two egress filter containers of a task Pod
    /// (`egress-init` and the `egress-filter` sidecar); not set: requests
    /// 50m CPU and 64Mi, limits 200m and 128Mi. The sidecar adds them to the
    /// Pod's demand; `egress-init` ends before the other containers start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_filter_resources: Option<ResourceSettings>,
    /// The log level of every automation worker, a `tracing` filter such as
    /// `info` or `narsor=debug`. The controller gives it to each worker Pod
    /// as `RUST_LOG`; not set: the worker logs at `info`. A change takes
    /// effect when the controller restarts, which replaces the worker Pods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_worker_log: Option<String>,
    /// The `egress-init` image of the task Pods, by digest. Not a key of
    /// `backend.yaml`: the controller sets it from `NARSOR_EGRESS_INIT_IMAGE`
    /// (which Helm renders from `images.egressInit` at every upgrade).
    #[serde(skip)]
    pub egress_init_image: Option<String>,
    /// The `egress-filter` image of the task Pods, by digest. Not a key of
    /// `backend.yaml`: the controller sets it from
    /// `NARSOR_EGRESS_FILTER_IMAGE` (Helm: `images.egressFilter`).
    #[serde(skip)]
    pub egress_filter_image: Option<String>,
}

/// CPU and memory of a task Pod.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskResourceSettings {
    /// CPU in millicores (`1000` = one core).
    pub cpu_millicores: u32,
    /// Memory in MiB.
    pub memory_mib: u64,
}

/// Limits, and optionally requests, of one kind of Pod. It reads either
/// `{ limits: {..}, requests: {..} }` (`requests` is optional) or the flat
/// `{ cpu_millicores, memory_mib }`, which means requests = limits. It writes
/// the flat shape when it has no requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ResourceFields", into = "ResourceShapes")]
pub struct ResourceSettings {
    pub limits: TaskResourceSettings,
    /// Not set: the limits.
    pub requests: Option<TaskResourceSettings>,
}

/// Every key either shape may hold. One struct, not an untagged enum, so a
/// wrong key is named in the parse error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceFields {
    #[serde(default)]
    cpu_millicores: Option<u32>,
    #[serde(default)]
    memory_mib: Option<u64>,
    #[serde(default)]
    limits: Option<TaskResourceSettings>,
    #[serde(default)]
    requests: Option<TaskResourceSettings>,
}

impl TryFrom<ResourceFields> for ResourceSettings {
    type Error = String;

    fn try_from(fields: ResourceFields) -> Result<Self, Self::Error> {
        let flat = fields.cpu_millicores.is_some() || fields.memory_mib.is_some();
        match (fields.limits, flat) {
            (Some(_), true) => Err(
                "use either `limits` (and `requests`) or `cpu_millicores` and `memory_mib`, not both"
                    .to_string(),
            ),
            (Some(limits), false) => Ok(Self {
                limits,
                requests: fields.requests,
            }),
            (None, _) if fields.requests.is_some() => {
                Err("`requests` needs `limits`".to_string())
            }
            (None, _) => match (fields.cpu_millicores, fields.memory_mib) {
                (Some(cpu_millicores), Some(memory_mib)) => Ok(Self::flat(TaskResourceSettings {
                    cpu_millicores,
                    memory_mib,
                })),
                (None, _) => Err("missing field `cpu_millicores`".to_string()),
                (_, None) => Err("missing field `memory_mib`".to_string()),
            },
        }
    }
}

/// The written shape: flat without requests, nested with them.
#[derive(Serialize)]
#[serde(untagged)]
enum ResourceShapes {
    Nested(NestedResources),
    Flat(TaskResourceSettings),
}

#[derive(Serialize)]
struct NestedResources {
    limits: TaskResourceSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<TaskResourceSettings>,
}

impl From<ResourceSettings> for ResourceShapes {
    fn from(settings: ResourceSettings) -> Self {
        match settings.requests {
            Some(requests) => Self::Nested(NestedResources {
                limits: settings.limits,
                requests: Some(requests),
            }),
            None => Self::Flat(settings.limits),
        }
    }
}

impl ResourceSettings {
    /// Requests equal to the limits.
    pub fn flat(limits: TaskResourceSettings) -> Self {
        Self {
            limits,
            requests: None,
        }
    }

    /// The requests and the limits of a Pod: a missing request is the limit.
    pub fn pair(&self) -> ResourcePair {
        ResourcePair {
            requests: self.requests.unwrap_or(self.limits),
            limits: self.limits,
        }
    }
}

/// What a Pod requests and what it may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourcePair {
    pub requests: TaskResourceSettings,
    pub limits: TaskResourceSettings,
}

/// The UID of the `egress-filter` container of a task Pod. The nftables
/// rules of `egress-init` exempt it, so the task must never run as it.
pub const EGRESS_FILTER_UID: u32 = 65532;

/// The size of each egress filter container when `egress_filter_resources`
/// is not set.
const EGRESS_FILTER_DEFAULT: ResourceSettings = ResourceSettings {
    limits: TaskResourceSettings {
        cpu_millicores: 200,
        memory_mib: 128,
    },
    requests: Some(TaskResourceSettings {
        cpu_millicores: 50,
        memory_mib: 64,
    }),
};

/// The reader Pod's size when `reader_resources` is not set.
const READER_DEFAULT: TaskResourceSettings = TaskResourceSettings {
    cpu_millicores: 250,
    memory_mib: 512,
};

fn default_task_secret() -> String {
    "narsor-task-secrets".to_string()
}

fn default_task_resources() -> ResourceSettings {
    ResourceSettings::flat(TaskResourceSettings {
        cpu_millicores: 1000,
        memory_mib: 2048,
    })
}

fn default_storage_mib() -> u64 {
    10 * 1024
}

fn default_service_account() -> String {
    "narsor-task".to_string()
}

fn default_id() -> u32 {
    1000
}

fn default_start_timeout() -> u64 {
    15 * 60
}

impl KubernetesBackendConfig {
    /// A configuration with the defaults and the one value that has none.
    pub fn new(storage_class: impl Into<String>) -> Self {
        Self {
            namespace: None,
            storage_class: storage_class.into(),
            storage_mib: default_storage_mib(),
            workload_service_account: default_service_account(),
            run_as_user: default_id(),
            run_as_group: default_id(),
            fs_group: default_id(),
            claude_profile_secret: None,
            start_timeout_secs: default_start_timeout(),
            runtime_bundle: None,
            task_secret: default_task_secret(),
            default_task_resources: default_task_resources(),
            max_task_resources: None,
            automation_worker_resources: None,
            reader_resources: None,
            egress_filter_resources: None,
            automation_worker_log: None,
            egress_init_image: None,
            egress_filter_image: None,
        }
    }

    /// The most one task may ask for (its limits): [`Self::max_task_resources`],
    /// else the default limits.
    pub fn max_task_resources(&self) -> TaskResourceSettings {
        self.max_task_resources
            .unwrap_or(self.default_task_resources.limits)
    }

    /// Requests and limits of an automation worker Pod:
    /// `automation_worker_resources`, else `default_task_resources`.
    pub fn automation_worker_resources(&self) -> ResourcePair {
        self.automation_worker_resources
            .unwrap_or(self.default_task_resources)
            .pair()
    }

    /// Requests and limits of a reader Pod: `reader_resources`, else 250m and
    /// 512Mi.
    pub fn reader_resources(&self) -> ResourcePair {
        self.reader_resources
            .unwrap_or(ResourceSettings::flat(READER_DEFAULT))
            .pair()
    }

    /// Requests and limits of each egress filter container:
    /// `egress_filter_resources`, else requests 50m and 64Mi, limits 200m and
    /// 128Mi.
    pub fn egress_filter_resources(&self) -> ResourcePair {
        self.egress_filter_resources
            .unwrap_or(EGRESS_FILTER_DEFAULT)
            .pair()
    }

    /// What a task Pod with the limits `limit` requests: the default request,
    /// each value capped at the limit; without a default request, the limit.
    pub fn task_requests(&self, limit: TaskResourceSettings) -> TaskResourceSettings {
        match self.default_task_resources.requests {
            Some(request) => TaskResourceSettings {
                cpu_millicores: request.cpu_millicores.min(limit.cpu_millicores),
                memory_mib: request.memory_mib.min(limit.memory_mib),
            },
            None => limit,
        }
    }

    /// Every problem with the configuration, empty when it is usable. The
    /// controller does not call this: it is for an operator's check.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(namespace) = &self.namespace {
            if !is_dns_label(namespace) {
                problems.push(format!("namespace '{namespace}' is not a DNS-1123 label"));
            }
        }
        if !is_dns_subdomain(&self.storage_class) {
            problems.push(format!(
                "storage_class '{}' is not a valid name",
                self.storage_class
            ));
        }
        if self.storage_mib == 0 {
            problems.push("storage_mib must be at least 1".to_string());
        }
        if !is_dns_subdomain(&self.workload_service_account) {
            problems.push(format!(
                "workload_service_account '{}' is not a valid name",
                self.workload_service_account
            ));
        }
        if self.run_as_user == 0 || self.run_as_group == 0 || self.fs_group == 0 {
            problems.push("run_as_user, run_as_group and fs_group must not be 0 (root)".into());
        }
        if self.run_as_user == EGRESS_FILTER_UID {
            problems.push(format!(
                "run_as_user {EGRESS_FILTER_UID} is the egress filter's UID, which the egress \
                 rules exempt: choose another UID for the task"
            ));
        }
        if let Some(secret) = &self.claude_profile_secret {
            if !is_dns_subdomain(secret) {
                problems.push(format!(
                    "claude_profile_secret '{secret}' is not a valid Secret name"
                ));
            }
        }
        if self.start_timeout_secs == 0 {
            problems.push("start_timeout_secs must be at least 1".to_string());
        }
        if !is_dns_subdomain(&self.task_secret) {
            problems.push(format!(
                "task_secret '{}' is not a valid Secret name",
                self.task_secret
            ));
        }
        let default = self.default_task_resources.limits;
        let max = self.max_task_resources();
        if default.cpu_millicores > max.cpu_millicores || default.memory_mib > max.memory_mib {
            problems
                .push("default_task_resources must not be above max_task_resources".to_string());
        }
        resource_problems(
            "default_task_resources",
            &self.default_task_resources,
            &mut problems,
        );
        for (key, settings) in [
            (
                "automation_worker_resources",
                &self.automation_worker_resources,
            ),
            ("reader_resources", &self.reader_resources),
            ("egress_filter_resources", &self.egress_filter_resources),
        ] {
            if let Some(settings) = settings {
                resource_problems(key, settings, &mut problems);
            }
        }
        problems
    }
}

/// Zero values, and a request above its limit, of the resource key `key`.
fn resource_problems(key: &str, settings: &ResourceSettings, problems: &mut Vec<String>) {
    let ResourcePair { requests, limits } = settings.pair();
    for (what, amount) in [("limits", limits), ("requests", requests)] {
        if amount.cpu_millicores == 0 || amount.memory_mib == 0 {
            problems.push(format!(
                "{key}: the {what} must ask for some CPU and memory"
            ));
        }
    }
    if requests.cpu_millicores > limits.cpu_millicores {
        problems.push(format!(
            "{key}: the CPU request must not be above the CPU limit"
        ));
    }
    if requests.memory_mib > limits.memory_mib {
        problems.push(format!(
            "{key}: the memory request must not be above the memory limit"
        ));
    }
}

/// `secret-name/key` → its parts, when both are valid.
pub fn split_secret_key(mapping: &str) -> Option<(&str, &str)> {
    let (secret, key) = mapping.split_once('/')?;
    (is_dns_subdomain(secret) && is_secret_key(key)).then_some((secret, key))
}

/// Settings the configuration no longer has. A file that still names one
/// fails to parse; the check says which setting to delete.
pub const REMOVED_SETTINGS: [&str; 5] = [
    "allowed_registries",
    "allowed_secrets",
    "harness_home",
    "claude_profile_files",
    "catalog_dir",
];

/// Every problem with the configuration text `yaml`, empty when it parses
/// and keeps the rules.
pub fn config_problems(yaml: &str) -> Vec<String> {
    match serde_yaml::from_str::<KubernetesBackendConfig>(yaml) {
        Ok(config) => config.problems(),
        Err(error) => {
            let message = error.to_string();
            let removed_setting = REMOVED_SETTINGS
                .iter()
                .find(|key| message.contains(&format!("unknown field `{key}`")));
            vec![match removed_setting {
                Some(key) => {
                    format!("removed setting '{key}': delete it from the backend configuration")
                }
                None => format!("not a valid backend configuration: {message}"),
            }]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "storage_class: narsor-delete\n";

    fn problems_of(extra: &str) -> Vec<String> {
        config_problems(&format!("{VALID}{extra}"))
    }

    #[test]
    fn a_valid_configuration_has_no_problems() {
        assert_eq!(config_problems(VALID), Vec::<String>::new());
    }

    #[test]
    fn the_rules_name_each_unsafe_value() {
        // (extra setting, text the problem names)
        let cases = [
            ("run_as_user: 0\n", "must not be 0 (root)"),
            ("namespace: Narsor\n", "namespace 'Narsor'"),
            ("storage_mib: 0\n", "storage_mib"),
            ("claude_profile_secret: Profile\n", "claude_profile_secret"),
            // The nftables rules exempt the filter's UID: a task with it
            // would bypass the egress filter.
            (
                "run_as_user: 65532\n",
                "run_as_user 65532 is the egress filter's UID",
            ),
        ];
        for (extra, named) in cases {
            let problems = problems_of(extra);
            assert!(
                problems.iter().any(|problem| problem.contains(named)),
                "{extra:?}: {problems:?}"
            );
        }
    }

    fn parse(extra: &str) -> KubernetesBackendConfig {
        serde_yaml::from_str(&format!("{VALID}{extra}")).expect("parses")
    }

    fn amount(cpu_millicores: u32, memory_mib: u64) -> TaskResourceSettings {
        TaskResourceSettings {
            cpu_millicores,
            memory_mib,
        }
    }

    fn pair(requests: TaskResourceSettings, limits: TaskResourceSettings) -> ResourcePair {
        ResourcePair { requests, limits }
    }

    #[test]
    fn resource_keys_take_the_flat_and_the_nested_shape() {
        const NESTED: &str = "  limits: { cpu_millicores: 250, memory_mib: 256 }\n";
        // (key, its text, resolved requests and limits)
        let cases = [
            (
                "reader_resources",
                "reader_resources: { cpu_millicores: 100, memory_mib: 128 }\n".to_string(),
                pair(amount(100, 128), amount(100, 128)),
            ),
            (
                "reader_resources",
                format!(
                    "reader_resources:\n{NESTED}  requests: {{ cpu_millicores: 50, memory_mib: 64 }}\n"
                ),
                pair(amount(50, 64), amount(250, 256)),
            ),
            (
                "automation_worker_resources",
                format!("automation_worker_resources:\n{NESTED}"),
                pair(amount(250, 256), amount(250, 256)),
            ),
            (
                "egress_filter_resources",
                format!(
                    "egress_filter_resources:\n{NESTED}  requests: {{ cpu_millicores: 20, memory_mib: 32 }}\n"
                ),
                pair(amount(20, 32), amount(250, 256)),
            ),
        ];
        for (key, text, expected) in cases {
            let config = parse(&text);
            let resolved = match key {
                "reader_resources" => config.reader_resources(),
                "egress_filter_resources" => config.egress_filter_resources(),
                _ => config.automation_worker_resources(),
            };
            assert_eq!(resolved, expected, "{text}");
        }

        let nested_default = parse(
            "default_task_resources:\n  limits: { cpu_millicores: 1000, memory_mib: 2048 }\n  requests: { cpu_millicores: 250, memory_mib: 1024 }\n",
        );
        assert_eq!(nested_default.max_task_resources(), amount(1000, 2048));

        // (text, what the problem must name)
        let wrong_shapes = [
            (
                "reader_resources:\n  limits: { cpu_millicores: 1, memory_mib: 1, gpu: 1 }\n",
                "unknown field `gpu`",
            ),
            (
                "default_task_resources: { cpu_millicores: 1, memory: 1 }\n",
                "unknown field `memory`",
            ),
            (
                "default_task_resources: { cpu_millicores: 1 }\n",
                "missing field `memory_mib`",
            ),
            (
                "reader_resources:\n  cpu_millicores: 1\n  limits: { cpu_millicores: 1, memory_mib: 1 }\n",
                "not both",
            ),
            (
                "reader_resources:\n  requests: { cpu_millicores: 1, memory_mib: 1 }\n",
                "`requests` needs `limits`",
            ),
        ];
        for (text, named) in wrong_shapes {
            let problems = problems_of(text);
            assert_eq!(problems.len(), 1, "{text}");
            assert!(
                problems[0].starts_with("not a valid backend configuration")
                    && problems[0].contains(named),
                "{text}: {problems:?}"
            );
        }
    }

    #[test]
    fn without_their_keys_the_worker_takes_the_task_default_and_the_reader_and_the_filter_their_fixed_size(
    ) {
        let flat = parse("");
        assert_eq!(
            flat.egress_filter_resources(),
            pair(amount(50, 64), amount(200, 128))
        );
        assert_eq!(
            flat.automation_worker_resources(),
            pair(amount(1000, 2048), amount(1000, 2048))
        );
        assert_eq!(
            flat.reader_resources(),
            pair(amount(250, 512), amount(250, 512))
        );

        let nested = parse(
            "default_task_resources:\n  limits: { cpu_millicores: 1000, memory_mib: 2048 }\n  requests: { cpu_millicores: 250, memory_mib: 1024 }\n",
        );
        assert_eq!(
            nested.automation_worker_resources(),
            pair(amount(250, 1024), amount(1000, 2048))
        );
    }

    #[test]
    fn the_task_request_is_the_default_request_capped_at_the_task_limit() {
        let with_requests = parse(
            "default_task_resources:\n  limits: { cpu_millicores: 1000, memory_mib: 2048 }\n  requests: { cpu_millicores: 250, memory_mib: 1024 }\n",
        );
        // (task limit, task request)
        let cases = [
            (amount(1000, 2048), amount(250, 1024)),
            (amount(200, 3000), amount(200, 1024)),
        ];
        for (limit, request) in cases {
            assert_eq!(with_requests.task_requests(limit), request);
        }
        assert_eq!(
            parse("").task_requests(amount(1500, 3072)),
            amount(1500, 3072)
        );
    }

    #[test]
    fn resource_rules_name_the_key_of_each_unsafe_value() {
        // (extra setting, text the problem names)
        let cases = [
            ("default_task_resources:\n  limits: { cpu_millicores: 1000, memory_mib: 2048 }\n  requests: { cpu_millicores: 1001, memory_mib: 1 }\n", "default_task_resources: the CPU request must not be above"),
            ("automation_worker_resources:\n  limits: { cpu_millicores: 100, memory_mib: 128 }\n  requests: { cpu_millicores: 200, memory_mib: 64 }\n", "automation_worker_resources: the CPU request must not be above"),
            ("reader_resources:\n  limits: { cpu_millicores: 100, memory_mib: 128 }\n  requests: { cpu_millicores: 50, memory_mib: 129 }\n", "reader_resources: the memory request must not be above"),
            ("automation_worker_resources:\n  limits: { cpu_millicores: 100, memory_mib: 128 }\n  requests: { cpu_millicores: 0, memory_mib: 64 }\n", "automation_worker_resources: the requests must ask for some"),
            ("reader_resources: { cpu_millicores: 0, memory_mib: 128 }\n", "reader_resources: the limits must ask for some"),
        ];
        for (extra, named) in cases {
            let problems = problems_of(extra);
            assert!(
                problems.iter().any(|problem| problem.contains(named)),
                "{extra:?}: {problems:?}"
            );
        }
    }

    #[test]
    fn nested_resources_with_requests_at_or_below_limits_have_no_problems() {
        let all = "default_task_resources:\n  limits: { cpu_millicores: 1000, memory_mib: 2048 }\n  requests: { cpu_millicores: 250, memory_mib: 1024 }\nautomation_worker_resources:\n  limits: { cpu_millicores: 250, memory_mib: 256 }\n  requests: { cpu_millicores: 250, memory_mib: 64 }\nreader_resources:\n  limits: { cpu_millicores: 250, memory_mib: 512 }\n";
        assert_eq!(problems_of(all), Vec::<String>::new());
    }

    #[test]
    fn a_removed_setting_is_named_and_another_parse_failure_is_not() {
        // (removed setting as an operator wrote it, its name)
        let cases = [
            ("allowed_registries: [ghcr.io/]\n", "allowed_registries"),
            ("harness_home:\n  mode: host\n", "harness_home"),
            (
                "claude_profile_files:\n  - settings=settings.json\n",
                "claude_profile_files",
            ),
            ("catalog_dir: /etc/narsor/catalog\n", "catalog_dir"),
        ];
        for (extra, key) in cases {
            assert_eq!(
                config_problems(&format!("{VALID}{extra}")),
                vec![format!(
                    "removed setting '{key}': delete it from the backend configuration"
                )]
            );
        }

        let problems = config_problems(&format!("{VALID}typo_setting: x\n"));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("not a valid backend configuration"));
    }
}
