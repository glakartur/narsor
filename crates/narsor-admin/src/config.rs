//! `admin.yaml`: what every instance of the fleet shares.

use std::path::{Path, PathBuf};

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
    /// The administrator confirms the cluster enforces NetworkPolicies.
    #[serde(default)]
    pub network_policies_enforced: bool,
    /// How long `instance add` waits for the controller.
    #[serde(default = "default_ready_timeout_secs")]
    pub ready_timeout_secs: u64,
    /// Extra chart values for every instance.
    #[serde(default = "empty_object")]
    pub values: serde_json::Value,
    /// The gateway release `upgrade --all` moves to the release's gateway
    /// image; `None`: the gateway is upgraded by hand.
    #[serde(default)]
    pub gateway: Option<GatewayRelease>,
}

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

fn default_gateway_release() -> String {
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
        Self::parse(&text)
            .map_err(|error| AdminError::Config(format!("{}: {error}", path.display())))
    }

    /// Parses and checks the text of an `admin.yaml`.
    pub fn parse(text: &str) -> Result<Self> {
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
