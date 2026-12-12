//! The Kubernetes backend configuration (`backend.yaml`) and its rules.
//!
//! The controller only parses it: a value the rules call a problem still
//! reaches the cluster, whose admission policy and Pod security context are
//! what enforce it. [`config_problems`] is the rules' one entry point for an
//! operator check such as `narsor-admin doctor`.

use serde::{Deserialize, Serialize};

use crate::claude_profile::{self, is_secret_key};
use crate::config::{HarnessHome, HomeMode};
use crate::dns_name::{is_dns_label, is_dns_subdomain};

/// What the operator configures for a Kubernetes backend.
///
/// ```yaml
/// storage_class: narsor-delete
/// storage_mib: 10240
/// workload_service_account: narsor-task
/// allowed_registries: [ghcr.io/acme/, ghcr.io/narsor/]
/// allowed_secrets: [narsor-github/token]
/// ```
///
/// The same values parameterize the admission policy
/// (`deploy/kubernetes/admission-policy.yaml`); keep them in step.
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
    /// Registry prefixes (`ghcr.io/acme/`) every image must come from.
    pub allowed_registries: Vec<String>,
    /// The `secret-name/key` pairs of this namespace a task may mount —
    /// the fixed secret mappings of KTD6.
    #[serde(default)]
    pub allowed_secrets: Vec<String>,
    /// Optional dedicated Claude Code profile Secret, mounted read-only into
    /// every Claude Code runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_profile_secret: Option<String>,
    /// Optional `secret-key=relative/path` mappings for profile files.
    /// Empty maps the one key `settings.json` to `settings.json`.
    #[serde(default)]
    pub claude_profile_files: Vec<String>,
    /// How long a Pod may stay Pending (an image that never pulls, a
    /// launch Secret that never arrived) before it counts as dead.
    #[serde(default = "default_start_timeout")]
    pub start_timeout_secs: u64,
    /// Which HOME and harness configuration the runner gives every action,
    /// on every Pod start. The default keeps the private HOME on the task
    /// storage. `host` is the image's HOME — not on the task volume, so a
    /// new Pod starts without the harness sessions of the last one — and a
    /// harness directory must be a path the image or a mount provides.
    #[serde(default)]
    pub harness_home: HarnessHome,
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
    /// A configuration with the defaults and the two values that have none.
    pub fn new(storage_class: impl Into<String>, allowed_registries: Vec<String>) -> Self {
        Self {
            namespace: None,
            storage_class: storage_class.into(),
            storage_mib: default_storage_mib(),
            workload_service_account: default_service_account(),
            run_as_user: default_id(),
            run_as_group: default_id(),
            fs_group: default_id(),
            allowed_registries,
            allowed_secrets: Vec::new(),
            claude_profile_secret: None,
            claude_profile_files: Vec::new(),
            start_timeout_secs: default_start_timeout(),
            harness_home: HarnessHome::default(),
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
        if self.allowed_registries.is_empty() {
            problems.push("allowed_registries must name at least one registry prefix".into());
        }
        for registry in &self.allowed_registries {
            // A prefix without its slash would let `ghcr.io/acme` admit
            // `ghcr.io/acme-evil/…`.
            if !registry.ends_with('/') || registry.len() < 2 || registry.contains('@') {
                problems.push(format!(
                    "allowed registry '{registry}' must be a prefix ending in '/'"
                ));
            }
        }
        for mapping in &self.allowed_secrets {
            if split_secret_key(mapping).is_none() {
                problems.push(format!(
                    "allowed secret '{mapping}' must be 'secret-name/key'"
                ));
            }
        }
        if let Some(secret) = &self.claude_profile_secret {
            if !is_dns_subdomain(secret) {
                problems.push(format!(
                    "claude_profile_secret '{secret}' is not a valid Secret name"
                ));
            }
            for mapping in &self.claude_profile_files {
                if claude_profile::parse_mapping(mapping).is_none() {
                    problems.push(format!(
                        "Claude profile file '{mapping}' must be 'secret-key=relative/path'"
                    ));
                }
            }
            if self.harness_home.mode != HomeMode::Private
                || self.harness_home.claude_config_dir.is_some()
            {
                problems.push(
                    "claude_profile_secret requires private HOME and no custom claude_config_dir"
                        .into(),
                );
            }
        }
        if self.harness_home.claude_profile_source.is_some() {
            problems.push(
                "harness_home.claude_profile_source is not set by hand; \
                 configure claude_profile_secret"
                    .into(),
            );
        }
        if self.start_timeout_secs == 0 {
            problems.push("start_timeout_secs must be at least 1".to_string());
        }
        problems
    }

    /// The profile Secret's keys and the paths in Claude's configuration
    /// directory they are files at, in the order configured.
    pub fn claude_profile_mappings(&self) -> Vec<(String, String)> {
        claude_profile::profile_mappings(&self.claude_profile_files)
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
    problems_with_removed(yaml, &REMOVED_SETTINGS)
}

fn problems_with_removed(yaml: &str, removed: &[&str]) -> Vec<String> {
    match serde_yaml::from_str::<KubernetesBackendConfig>(yaml) {
        Ok(config) => config.problems(),
        Err(error) => {
            let message = error.to_string();
            let removed_setting = removed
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

    const VALID: &str = "storage_class: narsor-delete\nallowed_registries: [ghcr.io/acme/]\n";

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
            ("allowed_secrets: [no-key]\n", "allowed secret 'no-key'"),
            (
                "harness_home:\n  claude_profile_source: /mnt/profile\n",
                "claude_profile_source",
            ),
        ];
        for (extra, named) in cases {
            let problems = problems_of(extra);
            assert!(
                problems.iter().any(|problem| problem.contains(named)),
                "{extra:?}: {problems:?}"
            );
        }
        let problems =
            config_problems("storage_class: narsor-delete\nallowed_registries: [ghcr.io/acme]\n");
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("ending in '/'")),
            "{problems:?}"
        );
    }

    #[test]
    fn a_removed_setting_is_named_and_another_parse_failure_is_not() {
        // The four REMOVED_SETTINGS are still fields here, so a stand-in key
        // drives the detection.
        let removed = ["legacy_setting"];

        let problems = problems_with_removed(&format!("{VALID}legacy_setting: x\n"), &removed);
        assert_eq!(
            problems,
            vec!["removed setting 'legacy_setting': delete it from the backend configuration"]
        );

        let problems = problems_with_removed(&format!("{VALID}typo_setting: x\n"), &removed);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("not a valid backend configuration"));
    }
}
