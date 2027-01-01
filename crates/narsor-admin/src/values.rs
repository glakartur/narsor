//! The chart values of one instance: the admin's `values` first, then the
//! keys `narsor-admin` owns.

use serde_json::{json, Value};

use crate::config::{owner_match_word, AdminConfig};
use crate::images::ImageSet;
use crate::names::InstanceName;
use crate::{AdminError, Result};

/// The Secret that holds the bootstrap enrollment code (key `code`).
pub const BOOTSTRAP_SECRET: &str = "narsor-bootstrap-enrollment";

/// An RBAC subject the instance's owner role is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject(Value);

impl Subject {
    /// `User:alice`, `Group:devs` or `ServiceAccount:ns/name` (the kind is
    /// matched without regard to case).
    pub fn parse(text: &str) -> Result<Self> {
        let refuse = || {
            AdminError::Invalid(format!(
                "--subject '{text}' is not User:<name>, Group:<name> or \
                 ServiceAccount:<namespace>/<name>"
            ))
        };
        let (kind, name) = text.split_once(':').ok_or_else(refuse)?;
        if name.is_empty() {
            return Err(refuse());
        }
        let rbac = "rbac.authorization.k8s.io";
        let value = match kind.to_ascii_lowercase().as_str() {
            "user" => json!({"kind": "User", "name": name, "apiGroup": rbac}),
            "group" => json!({"kind": "Group", "name": name, "apiGroup": rbac}),
            "serviceaccount" => {
                let (namespace, account) = name.split_once('/').ok_or_else(refuse)?;
                if namespace.is_empty() || account.is_empty() {
                    return Err(refuse());
                }
                json!({"kind": "ServiceAccount", "name": account, "namespace": namespace})
            }
            _ => return Err(refuse()),
        };
        Ok(Self(value))
    }

    /// A subject read back from a release's values.
    pub fn from_value(value: Value) -> Self {
        Self(value)
    }

    /// The RBAC subject object.
    pub fn to_value(&self) -> Value {
        self.0.clone()
    }
}

/// The chart values of `name`'s instance. `owner_value` is the value of
/// `instance add --owner`; without it the instance has no owner rule.
pub fn instance_values(
    config: &AdminConfig,
    name: &InstanceName,
    subjects: &[Subject],
    owner_value: Option<&str>,
    images: &ImageSet,
    seed: bool,
) -> Value {
    let mut values = config.values.clone();
    let mut owned = vec![
        ("user", json!(name.user)),
        ("namespace", json!(name.namespace)),
        ("images.server", json!(images.server)),
        ("images.controller", json!(images.controller)),
        ("images.runtime", json!(images.runtime)),
        ("images.egressInit", json!(images.egress_init)),
        ("images.egressFilter", json!(images.egress_filter)),
        ("oidc.issuer", json!(config.oidc.issuer)),
        ("oidc.audience", json!(config.oidc.audience)),
        ("seed", json!(seed)),
        (
            "owner.kubeSubjects",
            Value::Array(subjects.iter().map(Subject::to_value).collect()),
        ),
        // Always written, so the admin's `values` never supply a rule.
        ("owner.claim", json!(config.owner.claim)),
        ("owner.match", json!(owner_match_word(config.owner.r#match))),
        ("owner.value", json!(owner_value.unwrap_or_default())),
        ("bootstrapEnrollment.secretName", json!(BOOTSTRAP_SECRET)),
        ("gateway.namespace", json!(config.system_namespace)),
    ];
    if let Some(class) = &config.task_storage_class {
        owned.push(("storageClass", json!(class)));
    }
    // Plan D's client values, only when the admin set them.
    let oidc = &config.oidc;
    for (path, value) in [
        ("oidc.clientId", oidc.client_id.as_ref().map(|v| json!(v))),
        (
            "oidc.clientScopes",
            oidc.client_scopes.as_ref().map(|v| json!(v)),
        ),
        (
            "oidc.clientExtraParams",
            oidc.client_extra_params.as_ref().map(|v| json!(v)),
        ),
        (
            "oidc.clientRedirectUri",
            oidc.client_redirect_uri.as_ref().map(|v| json!(v)),
        ),
    ] {
        if let Some(value) = value {
            owned.push((path, value));
        }
    }
    for (path, value) in owned {
        set_path(&mut values, path, value);
    }
    values
}

/// Sets the dotted `path` in `target`, making (or replacing with) objects
/// on the way.
pub fn set_path(target: &mut Value, path: &str, value: Value) {
    let mut node = target;
    let mut segments = path.split('.').peekable();
    while let Some(segment) = segments.next() {
        if !node.is_object() {
            *node = Value::Object(serde_json::Map::new());
        }
        let map = node.as_object_mut().expect("an object");
        if segments.peek().is_none() {
            map.insert(segment.to_string(), value);
            return;
        }
        node = map
            .entry(segment.to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    pub(crate) fn image_set() -> ImageSet {
        ImageSet {
            version: "1.4.0".to_string(),
            server: format!("r.example/narsor/server@{DIGEST}"),
            controller: format!("r.example/narsor/controller@{DIGEST}"),
            runtime: format!("r.example/narsor/runtime@{DIGEST}"),
            egress_init: format!("r.example/narsor/egress-init@{DIGEST}"),
            egress_filter: format!("r.example/narsor/egress-filter@{DIGEST}"),
            extra: Default::default(),
        }
    }

    #[test]
    fn admin_values_cannot_override_owned_keys() {
        let config = AdminConfig::parse(
            "chart: ./chart\ninstance_url: https://n.example/u/{user}\n\
             oidc: {issuer: https://issuer.example, audience: narsor}\n\
             values: {quota: {enabled: true}, user: mallory, seed: false, \
             owner: {value: mallory@example.com, claim: email, match: every_request}}\n",
        )
        .unwrap();
        let name = InstanceName::new("alice").unwrap();
        let subjects = [Subject::parse("group:devs").unwrap()];
        let values = instance_values(&config, &name, &subjects, None, &image_set(), true);
        assert_eq!(values["quota"]["enabled"], true);
        assert_eq!(values["user"], "alice");
        assert_eq!(values["namespace"], "narsor-u-alice");
        assert_eq!(values["seed"], true);
        assert_eq!(values["images"]["runtime"], image_set().runtime);
        assert_eq!(values["images"]["egressInit"], image_set().egress_init);
        assert_eq!(values["images"]["egressFilter"], image_set().egress_filter);
        assert_eq!(
            values["owner"]["kubeSubjects"][0],
            json!({"kind": "Group", "name": "devs", "apiGroup": "rbac.authorization.k8s.io"})
        );
        // Without --owner the instance has no rule, whatever `values` say.
        assert_eq!(values["owner"]["value"], "");
        assert_eq!(values["owner"]["claim"], "sub");
        assert_eq!(values["owner"]["match"], "first_binding");
        assert_eq!(values["oidc"]["issuer"], "https://issuer.example");
        assert_eq!(
            values["bootstrapEnrollment"]["secretName"],
            BOOTSTRAP_SECRET
        );
        assert_eq!(values["gateway"]["namespace"], "narsor-system");
        assert!(values.get("storageClass").is_none());

        let with_class = AdminConfig::parse(
            "chart: ./chart\ninstance_url: https://n.example/u/{user}\n\
             oidc: {issuer: https://issuer.example, audience: narsor}\n\
             task_storage_class: ceph-delete\nvalues: {storageClass: other}\n",
        )
        .unwrap();
        let values = instance_values(&with_class, &name, &subjects, None, &image_set(), true);
        assert_eq!(values["storageClass"], "ceph-delete");
    }

    #[test]
    fn the_login_configuration_reaches_the_chart_values_in_the_chart_shape() {
        let name = InstanceName::new("alice").unwrap();
        let base = "chart: ./chart\ninstance_url: https://n.example/u/{user}\n";
        let without = AdminConfig::parse(&format!(
            "{base}oidc: {{issuer: https://issuer.example, audience: narsor}}\n"
        ))
        .unwrap();
        let values = instance_values(&without, &name, &[], None, &image_set(), true);
        assert_eq!(
            values["oidc"],
            json!({"issuer": "https://issuer.example", "audience": "narsor"})
        );

        let with = AdminConfig::parse(&format!(
            "{base}oidc:\n  issuer: https://issuer.example\n  audience: narsor\n  \
             client_id: narsor-cli\n  client_scopes: [openid]\n  \
             client_extra_params: {{audience: https://n.example}}\n  \
             client_redirect_uri: http://127.0.0.1:8400/callback\n"
        ))
        .unwrap();
        let values = instance_values(&with, &name, &[], None, &image_set(), true);
        assert_eq!(values["oidc"]["clientId"], "narsor-cli");
        assert_eq!(values["oidc"]["clientScopes"], json!(["openid"]));
        assert_eq!(
            values["oidc"]["clientExtraParams"],
            json!({"audience": "https://n.example"})
        );
        assert_eq!(
            values["oidc"]["clientRedirectUri"],
            "http://127.0.0.1:8400/callback"
        );
    }

    #[test]
    fn subjects_are_parsed() {
        assert_eq!(
            Subject::parse("ServiceAccount:ci/deployer")
                .unwrap()
                .to_value(),
            json!({"kind": "ServiceAccount", "name": "deployer", "namespace": "ci"})
        );
        for refused in ["alice", "Robot:x", "User:", "ServiceAccount:noslash"] {
            assert!(Subject::parse(refused).is_err(), "{refused}");
        }
    }
}
