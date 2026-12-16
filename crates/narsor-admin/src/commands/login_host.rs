//! The login host of the gateway: the one address below the base domain that
//! no instance may have. The gateway release is its only source.

use crate::cluster::Cluster;
use crate::config::{default_gateway_release, AdminConfig};
use crate::Result;

/// The login host the installed gateway release sets, if any.
pub(super) fn login_host(cluster: &dyn Cluster, config: &AdminConfig) -> Result<Option<String>> {
    let release = config
        .gateway
        .as_ref()
        .map_or_else(default_gateway_release, |gateway| gateway.release.clone());
    if cluster.release(&release)?.is_none() {
        return Ok(None);
    }
    Ok(cluster.release_values(&release)?["login"]["host"]
        .as_str()
        .filter(|host| !host.is_empty())
        .map(str::to_string))
}

/// Whether `user`'s instance would have the address `login_host`. In path
/// mode the instances share another host, so no name is taken.
pub(super) fn is_login_host(config: &AdminConfig, user: &str, login_host: &str) -> bool {
    reqwest::Url::parse(&config.instance_url_for(user))
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.eq_ignore_ascii_case(login_host))
        })
        .unwrap_or(false)
}
