//! `admin.yaml`: what every instance of the fleet shares.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use narsor_protocol::api::OwnerMatch;
use serde::Deserialize;

use crate::{AdminError, Result};

/// The environment variable that names the admin configuration.
pub const CONFIG_ENV: &str = "NARSOR_ADMIN_CONFIG";

/// The default URL of a release's `images.json`.
pub const DEFAULT_RELEASE_IMAGES_URL: &str =
    "https://github.com/glakartur/narsor/releases/download/{tag}/images.json";

/// The administrator's configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminConfig {
    /// The kubeconfig context; `None` is the current context.
    #[serde(default)]
    pub kube_context: Option<String>,
    /// Where the Helm releases live.
    #[serde(default = "default_system_namespace")]
    pub system_namespace: String,
    /// The instance chart: an `oci://` reference or a local path.
    pub chart: String,
    /// The chart version (`--version`).
    #[serde(default)]
    pub chart_version: Option<String>,
    /// The URL of an instance; `{user}` is replaced.
    pub instance_url: String,
    /// The OIDC values every instance trusts.
    pub oidc: OidcValues,
    /// The default of `--images`.
    #[serde(default)]
    pub images: Option<String>,
    /// Where a release tag's `images.json` is fetched; `{tag}` is replaced.
    #[serde(default = "default_release_images_url")]
    pub release_images_url: String,
    /// The instance namespace: who creates it and its metadata.
    #[serde(default)]
    pub namespace: NamespaceProfile,
    /// The StorageClass of task storage (chart value `storageClass`);
    /// `None` keeps the chart's default.
    #[serde(default)]
    pub task_storage_class: Option<String>,
    /// The directory of manifests applied to every instance namespace;
    /// a relative path is relative to `admin.yaml`.
    #[serde(default)]
    pub manifests: Option<PathBuf>,
    /// How long `instance add` waits for the controller.
    #[serde(default = "default_ready_timeout_secs")]
    pub ready_timeout_secs: u64,
    /// Whether `doctor` and `instance add` may create a short-lived Pod in
    /// the instance namespace when the cluster refuses to impersonate the
    /// controller.
    #[serde(default)]
    pub allow_probe_pod: bool,
    /// Extra chart values for every instance.
    #[serde(default = "empty_object")]
    pub values: serde_json::Value,
    /// The gateway release `upgrade --all` moves to the release's gateway
    /// image; `None`: the gateway is upgraded by hand.
    #[serde(default)]
    pub gateway: Option<GatewayRelease>,
    /// The owner rule `instance add --owner` pins on a new instance.
    #[serde(default)]
    pub owner: OwnerSettings,
}

/// The owner rule of new instances: which token claim holds the owner
/// value of `instance add --owner`, and how it applies. Pinned for each
/// instance at `instance add`; a later change applies only to new ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerSettings {
    /// The token claim compared with the owner value.
    #[serde(default = "default_owner_claim")]
    pub claim: String,
    /// `first_binding` or `every_request`.
    #[serde(default = "default_owner_match", rename = "match")]
    pub r#match: OwnerMatch,
}

impl Default for OwnerSettings {
    fn default() -> Self {
        Self {
            claim: default_owner_claim(),
            r#match: default_owner_match(),
        }
    }
}

fn default_owner_claim() -> String {
    "sub".to_string()
}

fn default_owner_match() -> OwnerMatch {
    OwnerMatch::FirstBinding
}

/// The chart word of `mode` (`first_binding` or `every_request`).
pub fn owner_match_word(mode: OwnerMatch) -> &'static str {
    match mode {
        OwnerMatch::FirstBinding => "first_binding",
        OwnerMatch::EveryRequest => "every_request",
    }
}

/// Who creates the instance namespace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NamespaceMode {
    /// `narsor-admin` creates the namespace and removes it with the
    /// instance.
    #[default]
    Create,
    /// The platform created the namespace; `narsor-admin` never writes or
    /// deletes it.
    Existing,
}

/// The instance namespace of the site profile.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamespaceProfile {
    /// Who creates the namespace.
    #[serde(default)]
    pub mode: NamespaceMode,
    /// The labels `narsor-admin` writes on a namespace it creates.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// The annotations `narsor-admin` writes on a namespace it creates.
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
}

/// Settings an older `admin.yaml` may still name, with why they went.
const REMOVED_SETTINGS: &[(&str, &str)] = &[(
    "network_policies_enforced",
    "the cluster's own policies and `narsor-admin doctor` decide what the cluster enforces",
)];

/// The `narsor-gateway` Helm release in the system namespace.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayRelease {
    /// The release name.
    #[serde(default = "default_gateway_release")]
    pub release: String,
    /// The gateway chart: an `oci://` reference or a local path.
    pub chart: String,
    /// The chart version (`--version`).
    #[serde(default)]
    pub chart_version: Option<String>,
}

pub(crate) fn default_gateway_release() -> String {
    "narsor-gateway".to_string()
}

/// The OIDC values of every instance.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcValues {
    /// The issuer.
    pub issuer: String,
    /// The audience.
    pub audience: String,
    /// The public client id clients log in with (`oidc.clientId`).
    #[serde(default)]
    pub client_id: Option<String>,
    /// The scopes clients ask for (`oidc.clientScopes`).
    #[serde(default)]
    pub client_scopes: Option<Vec<String>>,
    /// Extra authorization parameters, name to value
    /// (`oidc.clientExtraParams`, a map like the chart's).
    #[serde(default)]
    pub client_extra_params: Option<std::collections::BTreeMap<String, String>>,
    /// The redirect URI (`oidc.clientRedirectUri`).
    #[serde(default)]
    pub client_redirect_uri: Option<String>,
}

fn default_system_namespace() -> String {
    "narsor-system".to_string()
}

fn default_release_images_url() -> String {
    DEFAULT_RELEASE_IMAGES_URL.to_string()
}

fn default_ready_timeout_secs() -> u64 {
    300
}

fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

impl AdminConfig {
    /// Loads `path`, else `$NARSOR_ADMIN_CONFIG`, else
    /// `<user config dir>/admin.yaml`.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(path) => path.to_path_buf(),
            None => match std::env::var_os(CONFIG_ENV).filter(|v| !v.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => narsor_shared::config::user_config_dir()
                    .ok_or_else(|| {
                        AdminError::Config(format!(
                            "no configuration: pass --config or set {CONFIG_ENV}"
                        ))
                    })?
                    .join("admin.yaml"),
            },
        };
        let text = std::fs::read_to_string(&path).map_err(|error| {
            AdminError::Config(format!("cannot read {}: {error}", path.display()))
        })?;
        let mut config = Self::parse(&text)
            .map_err(|error| AdminError::Config(format!("{}: {error}", path.display())))?;
        if let (Some(manifests), Some(dir)) = (&config.manifests, path.parent()) {
            config.manifests = Some(dir.join(manifests));
        }
        Ok(config)
    }

    /// Parses and checks the text of an `admin.yaml`.
    pub fn parse(text: &str) -> Result<Self> {
        refuse_removed_settings(text)?;
        let config: Self =
            serde_yaml::from_str(text).map_err(|error| AdminError::Config(error.to_string()))?;
        let refuse = |why: &str| Err(AdminError::Config(why.to_string()));
        if config.chart.trim().is_empty() {
            return refuse("chart is empty; name the instance chart (oci://… or a path)");
        }
        if !config.instance_url.contains("{user}") {
            return refuse("instance_url must contain {user}, the user's name");
        }
        if !config.release_images_url.contains("{tag}") {
            return refuse("release_images_url must contain {tag}, the release tag");
        }
        if config.oidc.issuer.trim().is_empty() || config.oidc.audience.trim().is_empty() {
            return refuse("oidc.issuer and oidc.audience are required");
        }
        if !config.values.is_object() {
            return refuse("values must be a mapping of chart values");
        }
        if config
            .task_storage_class
            .as_deref()
            .is_some_and(|class| class.trim().is_empty())
        {
            return refuse("task_storage_class is empty; name a StorageClass or leave it out");
        }
        if config.owner.claim.trim().is_empty() {
            return refuse("owner.claim is empty; name a token claim (for example sub or email)");
        }
        if let Some(gateway) = &config.gateway {
            let release = gateway.release.as_bytes();
            let label = !release.is_empty()
                && release.len() <= 53
                && release[0].is_ascii_lowercase()
                && release
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
            if !label {
                return refuse("gateway.release must be a Helm release name (a-z, 0-9, '-')");
            }
            let chart = gateway.chart.trim();
            if chart.is_empty() || chart.starts_with('-') {
                return refuse("gateway.chart must name the gateway chart (oci://… or a path)");
            }
        }
        Ok(config)
    }

    /// The URL of `user`'s instance.
    pub fn instance_url_for(&self, user: &str) -> String {
        self.instance_url.replace("{user}", user)
    }
}

/// Refuses a setting an older `admin.yaml` may still name, by its name.
fn refuse_removed_settings(text: &str) -> Result<()> {
    let Ok(serde_yaml::Value::Mapping(document)) = serde_yaml::from_str(text) else {
        return Ok(());
    };
    for (setting, why) in REMOVED_SETTINGS {
        if document.contains_key(*setting) {
            return Err(AdminError::Config(format!(
                "{setting} was removed: {why}; delete it from the configuration"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "chart: ./chart\ninstance_url: https://n.example/u/{user}\n\
                        oidc: {issuer: https://issuer.example, audience: narsor}\n";

    #[test]
    fn admin_config_requires_the_user_placeholder() {
        let config = AdminConfig::parse(BASE).expect("a valid configuration");
        assert_eq!(config.system_namespace, "narsor-system");
        assert_eq!(config.ready_timeout_secs, 300);
        assert_eq!(
            config.instance_url_for("alice"),
            "https://n.example/u/alice"
        );

        let without_user = BASE.replace("/u/{user}", "/u/");
        let error = AdminConfig::parse(&without_user)
            .expect_err("no {user}")
            .to_string();
        assert!(error.contains("{user}"), "{error}");
        let unknown = format!("{BASE}colour: blue\n");
        let error = AdminConfig::parse(&unknown)
            .expect_err("unknown key")
            .to_string();
        assert!(error.contains("colour"), "{error}");

        let removed = format!("{BASE}network_policies_enforced: true\n");
        let error = AdminConfig::parse(&removed)
            .expect_err("removed setting")
            .to_string();
        assert!(
            error.contains("network_policies_enforced was removed"),
            "{error}"
        );
    }

    #[test]
    fn the_example_site_profiles_load_with_their_manifests() {
        let profiles = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/site-profiles");
        for (profile, mode, probe_pod) in [
            ("vanilla", NamespaceMode::Create, false),
            ("rancher-kyverno", NamespaceMode::Existing, true),
        ] {
            let config = AdminConfig::load(Some(&profiles.join(profile).join("admin.yaml")))
                .unwrap_or_else(|error| panic!("{profile}: {error}"));
            assert_eq!(config.namespace.mode, mode, "{profile}");
            assert_eq!(config.allow_probe_pod, probe_pod, "{profile}");
            assert!(config.task_storage_class.is_some(), "{profile}");
            let manifests = config.manifests.expect("a manifests directory");
            assert!(manifests.is_dir(), "{profile}: {}", manifests.display());
        }
    }

    #[test]
    fn the_owner_section_defaults_to_sub_first_binding_and_refuses_unknown_words() {
        let config = AdminConfig::parse(BASE).unwrap();
        assert_eq!(config.owner, OwnerSettings::default());
        assert_eq!(config.owner.claim, "sub");
        assert_eq!(config.owner.r#match, OwnerMatch::FirstBinding);
        let set = AdminConfig::parse(&format!(
            "{BASE}owner: {{claim: email, match: every_request}}\n"
        ))
        .unwrap();
        assert_eq!(set.owner.claim, "email");
        assert_eq!(set.owner.r#match, OwnerMatch::EveryRequest);
        for bad in [
            "owner: {match: always}",
            "owner: {claim: ''}",
            "owner: {value: alice}",
        ] {
            assert!(
                AdminConfig::parse(&format!("{BASE}{bad}\n")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_gateway_release_is_checked_before_it_reaches_helm() {
        let gateway = AdminConfig::parse(&format!("{BASE}gateway: {{chart: ./gateway}}\n"))
            .expect("a valid configuration");
        assert_eq!(gateway.gateway.unwrap().release, "narsor-gateway");
        for bad in [
            "gateway: {chart: --post-renderer=x}",
            "gateway: {chart: ./g, release: --dry-run}",
        ] {
            assert!(
                AdminConfig::parse(&format!("{BASE}{bad}\n")).is_err(),
                "{bad}"
            );
        }
    }
}
