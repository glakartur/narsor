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
    /// Where the `narsor-catalog` ConfigMap is mounted read-only: its flat
    /// keys `profile-<id>.yaml` are the profiles the controller assembles a
    /// task's environment from.
    #[serde(default = "default_catalog_dir")]
    pub catalog_dir: String,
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
    /// What a task gets when its owner asks for no resources.
    #[serde(default = "default_task_resources")]
    pub default_task_resources: TaskResourceSettings,
    /// The most one task may ask for; not set: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_task_resources: Option<TaskResourceSettings>,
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

fn default_catalog_dir() -> String {
    "/etc/narsor/catalog".to_string()
}

fn default_task_secret() -> String {
    "narsor-task-secrets".to_string()
}

fn default_task_resources() -> TaskResourceSettings {
    TaskResourceSettings {
        cpu_millicores: 1000,
        memory_mib: 2048,
    }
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
            catalog_dir: default_catalog_dir(),
            runtime_bundle: None,
            task_secret: default_task_secret(),
            default_task_resources: default_task_resources(),
            max_task_resources: None,
        }
    }

    /// The most one task may ask for: [`Self::max_task_resources`], else the
    /// default.
    pub fn max_task_resources(&self) -> TaskResourceSettings {
        self.max_task_resources
            .unwrap_or(self.default_task_resources)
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
        if !self.catalog_dir.starts_with('/') {
            problems.push(format!(
                "catalog_dir '{}' is not an absolute path",
                self.catalog_dir
            ));
        }
        if !is_dns_subdomain(&self.task_secret) {
            problems.push(format!(
                "task_secret '{}' is not a valid Secret name",
                self.task_secret
            ));
        }
        let default = self.default_task_resources;
        let max = self.max_task_resources();
        if default.cpu_millicores == 0 || default.memory_mib == 0 {
            problems.push("default_task_resources must ask for some CPU and memory".to_string());
        }
        if default.cpu_millicores > max.cpu_millicores || default.memory_mib > max.memory_mib {
            problems
                .push("default_task_resources must not be above max_task_resources".to_string());
        }
        problems
    }
}

/// `secret-name/key` → its parts, when both are valid.
pub fn split_secret_key(mapping: &str) -> Option<(&str, &str)> {
    let (secret, key) = mapping.split_once('/')?;
    (is_dns_subdomain(secret) && is_secret_key(key)).then_some((secret, key))
}

/// Settings the configuration no longer has. A file that still names one
/// fails to parse; the check says which setting to delete.
pub const REMOVED_SETTINGS: [&str; 4] = [
    "allowed_registries",
    "allowed_secrets",
    "harness_home",
    "claude_profile_files",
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
    fn a_removed_setting_is_named_and_another_parse_failure_is_not() {
        // (removed setting as an operator wrote it, its name)
        let cases = [
            ("allowed_registries: [ghcr.io/]\n", "allowed_registries"),
            ("harness_home:\n  mode: host\n", "harness_home"),
            (
                "claude_profile_files:\n  - settings=settings.json\n",
                "claude_profile_files",
            ),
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
