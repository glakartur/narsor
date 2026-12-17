//! `upgrade`: move instances to a release, the server before the
//! controller, a sleeping instance without waking it.

use std::io::Write;

use std::time::Duration;

use serde_json::Value;

use crate::cluster::{Cluster, Deployment};
use crate::config::{owner_match_word, AdminConfig};
use crate::images::ImageSet;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::values::{instance_values, set_path, Subject};
use crate::{AdminError, Result};

/// One step of an instance's upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeStep {
    /// `helm upgrade` with every image of the target except the
    /// controller, which is `controller_image`.
    Helm {
        /// The controller image this step installs.
        controller_image: String,
    },
    /// Wait for the Deployment's rollout.
    Rollout(&'static str),
}

/// Which instances to upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// Every instance of the registry.
    All,
    /// These users; each must be in the registry.
    Users(Vec<String>),
}

/// What happened to each instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeSummary {
    /// `(user, outcome)` in the order they ran.
    pub outcomes: Vec<(String, Outcome)>,
}

/// The outcome of one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Upgraded and rolled out.
    Upgraded,
    /// Asleep: applied, takes effect at the next wake.
    Asleep,
    /// Failed with the reason.
    Failed(String),
}

/// The steps of one instance.
pub fn upgrade_steps(
    asleep: bool,
    current: &Deployment,
    current_controller_image: &str,
    target: &ImageSet,
) -> Vec<UpgradeStep> {
    let to_target = UpgradeStep::Helm {
        controller_image: target.controller.clone(),
    };
    if asleep {
        // Applied without a rollout: the next wake starts the new images.
        return vec![to_target];
    }
    if current.images.contains(&target.server) {
        // A rerun after a failed step: the server is on the target, but its
        // rollout may not have finished; wait for it before the controller.
        return vec![
            UpgradeStep::Rollout("narsor-server"),
            to_target,
            UpgradeStep::Rollout("narsor-controller"),
        ];
    }
    vec![
        UpgradeStep::Helm {
            controller_image: current_controller_image.to_string(),
        },
        UpgradeStep::Rollout("narsor-server"),
        to_target,
        UpgradeStep::Rollout("narsor-controller"),
    ]
}

/// Upgrades the selected instances one after another; a failure is
/// reported and the next instance goes on. An error when any failed.
pub fn run(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    selection: Selection,
    images: &ImageSet,
    out: &mut dyn Write,
) -> Result<UpgradeSummary> {
    let registry = cluster.registry()?;
    let selection_all = selection == Selection::All;
    let users: Vec<String> = match selection {
        Selection::All => registry.keys().cloned().collect(),
        Selection::Users(users) => {
            let unknown: Vec<&str> = users
                .iter()
                .filter(|user| !registry.contains_key(*user))
                .map(String::as_str)
                .collect();
            if !unknown.is_empty() {
                return Err(AdminError::Invalid(format!(
                    "not in the registry: {}; see `narsor-admin instance list`",
                    unknown.join(", ")
                )));
            }
            users
        }
    };
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    let mut summary = UpgradeSummary {
        outcomes: Vec::new(),
    };
    for user in users {
        let namespace = &registry[&user].namespace;
        let outcome = match upgrade_one(cluster, config, &user, namespace, images, out) {
            Ok(outcome) => outcome,
            Err(error) => Outcome::Failed(error.to_string()),
        };
        let line = match &outcome {
            Outcome::Upgraded => format!("{user}: upgraded to {}", images.version),
            Outcome::Asleep => format!("{user}: asleep (applied at next wake)"),
            Outcome::Failed(reason) => format!("{user}: failed: {}", sanitize(reason)),
        };
        writeln!(out, "{line}").map_err(write)?;
        summary.outcomes.push((user, outcome));
    }
    let gateway_failed = match (&config.gateway, &selection_all) {
        (Some(gateway), true) => !upgrade_gateway(cluster, gateway, images, out)?,
        _ => false,
    };
    let failed = summary
        .outcomes
        .iter()
        .filter(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
        .count();
    if failed > 0 {
        return Err(AdminError::Failed(format!(
            "{failed} instance(s) failed to upgrade; rerun the command for them"
        )));
    }
    if gateway_failed {
        return Err(AdminError::Failed(
            "the gateway failed to upgrade; rerun the command".to_string(),
        ));
    }
    Ok(summary)
}

/// Moves the gateway release to the release's gateway image, after every
/// instance (an older gateway serves newer instances: the wire it uses is
/// small and stable). `false` when it failed; the line says why.
fn upgrade_gateway(
    cluster: &dyn Cluster,
    gateway: &crate::config::GatewayRelease,
    images: &ImageSet,
    out: &mut dyn Write,
) -> Result<bool> {
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    let Some(image) = images.extra.get("gateway") else {
        writeln!(
            out,
            "gateway: not upgraded (the release names no gateway image)"
        )
        .map_err(write)?;
        return Ok(true);
    };
    let description = format!("narsor {}", images.version);
    match cluster.helm_upgrade_gateway(gateway, image, &description) {
        Ok(()) => {
            writeln!(out, "gateway: upgraded to {}", images.version).map_err(write)?;
            Ok(true)
        }
        Err(error) => {
            writeln!(out, "gateway: failed: {}", sanitize(&error.to_string())).map_err(write)?;
            Ok(false)
        }
    }
}

fn upgrade_one(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    user: &str,
    namespace: &str,
    images: &ImageSet,
    out: &mut dyn Write,
) -> Result<Outcome> {
    let name = InstanceName::in_namespace(user, namespace)?;
    let server = cluster
        .deployment(&name.namespace, "narsor-server")?
        .ok_or_else(|| AdminError::Failed(format!("{} has no narsor-server", name.namespace)))?;
    // From the release, not the Deployment: the user may edit the
    // Deployment, and this image goes into the admin's release values.
    let current_controller = cluster.release_values(&name.release)?["images"]["controller"]
        .as_str()
        .map_or_else(|| images.controller.clone(), str::to_string);
    let asleep = server.replicas == 0;
    let values = upgrade_values(cluster, config, &name, images)?;
    if let Some(notice) = pinned_rule_notice(config, &values["owner"]) {
        writeln!(out, "{user}: {notice}").map_err(|error| AdminError::Failed(error.to_string()))?;
    }
    let description = format!("narsor {}", images.version);
    let timeout = Duration::from_secs(config.ready_timeout_secs);
    for step in upgrade_steps(asleep, &server, &current_controller, images) {
        match step {
            UpgradeStep::Helm { controller_image } => {
                let mut values = values.clone();
                set_path(
                    &mut values,
                    "images.controller",
                    Value::String(controller_image),
                );
                cluster.helm_upgrade(&name.release, &values, &description, false)?;
            }
            UpgradeStep::Rollout(deployment) => {
                cluster.rollout_status(&name.namespace, deployment, timeout)?;
            }
        }
    }
    Ok(if asleep {
        Outcome::Asleep
    } else {
        Outcome::Upgraded
    })
}

/// The values of an upgrade: the admin configuration and the target
/// images, `seed: false`, with `user`, `namespace` and `owner` taken back
/// from the release.
fn upgrade_values(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    name: &InstanceName,
    images: &ImageSet,
) -> Result<Value> {
    let current = cluster.release_values(&name.release)?;
    let subjects: Vec<Subject> = current["owner"]["kubeSubjects"]
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .map(Subject::from_value)
        .collect();
    let mut values = instance_values(config, name, &subjects, None, images, false);
    // The whole `owner` key: the rule pinned at `instance add` stays. A
    // release from before owner rules has no claim, match or value, so the
    // chart's defaults apply: an empty value, no rule.
    for key in ["user", "namespace", "owner"] {
        if !current[key].is_null() {
            set_path(&mut values, key, current[key].clone());
        }
    }
    Ok(values)
}

/// A notice when the instance's owner rule differs from the `owner`
/// section of `admin.yaml`: the instance keeps its pinned rule.
fn pinned_rule_notice(config: &AdminConfig, owner: &Value) -> Option<String> {
    owner["value"].as_str().filter(|value| !value.is_empty())?;
    let claim = owner["claim"].as_str().unwrap_or("sub");
    let mode = owner["match"].as_str().unwrap_or("first_binding");
    let configured_mode = owner_match_word(config.owner.r#match);
    if claim == config.owner.claim && mode == configured_mode {
        return None;
    }
    Some(format!(
        "notice: the owner rule stays as installed (claim {}, match {}); admin.yaml now \
         names claim {}, match {configured_mode}, which applies only to new instances",
        sanitize(claim),
        sanitize(mode),
        sanitize(&config.owner.claim)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::{FakeCluster, Op};
    use crate::commands::tests::{add_owned, add_ready, config, images, rule_status};
    use narsor_protocol::api::OwnerMatch;

    fn deployment(image: &str) -> Deployment {
        Deployment {
            replicas: 1,
            annotations: Default::default(),
            images: vec![image.to_string()],
        }
    }

    #[test]
    fn upgrade_steps_table() {
        let (old, new) = (images("1.4.0"), images("1.5.0"));
        let helm = |image: &str| UpgradeStep::Helm {
            controller_image: image.to_string(),
        };
        for (asleep, server, expected) in [
            (true, &old.server, vec![helm(&new.controller)]),
            (
                false,
                &old.server,
                vec![
                    helm(&old.controller),
                    UpgradeStep::Rollout("narsor-server"),
                    helm(&new.controller),
                    UpgradeStep::Rollout("narsor-controller"),
                ],
            ),
            (
                false,
                &new.server,
                vec![
                    UpgradeStep::Rollout("narsor-server"),
                    helm(&new.controller),
                    UpgradeStep::Rollout("narsor-controller"),
                ],
            ),
        ] {
            assert_eq!(
                upgrade_steps(asleep, &deployment(server), &old.controller, &new),
                expected,
                "asleep={asleep} server={server}"
            );
        }
    }

    #[test]
    fn upgrade_never_wakes_a_sleeping_instance() {
        let cluster = FakeCluster::default();
        let config = config("");
        add_ready(&cluster, &config, "alice", "1.4.0");
        cluster.set_replicas("narsor-u-alice", 0);
        cluster.ops.borrow_mut().clear();

        let mut out = Vec::new();
        let summary = run(
            &cluster,
            &config,
            Selection::All,
            &images("1.5.0"),
            &mut out,
        )
        .unwrap();
        assert_eq!(
            cluster.ops(),
            [Op::Helm {
                install: false,
                server: images("1.5.0").server,
                controller: images("1.5.0").controller,
            }]
        );
        let server = cluster
            .deployment("narsor-u-alice", "narsor-server")
            .unwrap()
            .unwrap();
        assert_eq!(server.replicas, 0);
        assert_eq!(summary.outcomes, [("alice".to_string(), Outcome::Asleep)]);
        let values = cluster.release_values("narsor-u-alice").unwrap();
        assert_eq!(values["seed"], false);
        assert_eq!(values["owner"]["kubeSubjects"][0]["name"], "alice");
    }

    #[test]
    fn upgrade_keeps_the_pinned_owner_rule_when_admin_yaml_changes() {
        let cluster = FakeCluster::default();
        cluster.set_status(
            "narsor-u-alice",
            rule_status(OwnerMatch::FirstBinding, false),
        );
        add_owned(
            &cluster,
            &config("owner: {claim: email}\n"),
            "alice",
            "alice@example.com",
        )
        .0
        .expect("add");
        let changed = config("owner: {claim: sub, match: every_request}\n");

        let mut out = Vec::new();
        run(
            &cluster,
            &changed,
            Selection::All,
            &images("1.5.0"),
            &mut out,
        )
        .unwrap();
        let owner = &cluster.release_values("narsor-u-alice").unwrap()["owner"];
        assert_eq!(owner["value"], "alice@example.com");
        assert_eq!(owner["claim"], "email");
        assert_eq!(owner["match"], "first_binding");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("alice: notice: the owner rule stays"), "{out}");

        // A release from before owner rules gets no rule from admin.yaml.
        add_ready(&cluster, &changed, "bob", "1.4.0");
        let release = "narsor-u-bob".to_string();
        let mut releases = cluster.releases.borrow_mut();
        let owner = &mut releases.get_mut(&release).unwrap().1["owner"];
        let subjects = owner["kubeSubjects"].clone();
        *owner = serde_json::json!({"kubeSubjects": subjects});
        drop(releases);
        let mut out = Vec::new();
        run(
            &cluster,
            &changed,
            Selection::Users(vec!["bob".to_string()]),
            &images("1.5.0"),
            &mut out,
        )
        .unwrap();
        let owner = &cluster.release_values(&release).unwrap()["owner"];
        assert_eq!(*owner, serde_json::json!({"kubeSubjects": subjects}));
        assert!(!String::from_utf8(out).unwrap().contains("notice"));
    }

    #[test]
    fn upgrade_continues_after_a_failed_instance() {
        let cluster = FakeCluster::default();
        let config = config("");
        for user in ["alice", "bob", "carol"] {
            add_ready(&cluster, &config, user, "1.4.0");
        }
        cluster.ops.borrow_mut().clear();
        // Three adds made calls 1–6 (install held, then release the hold);
        // alice's upgrade makes 7 and 8.
        cluster.fail_helm_call.set(Some(9));

        let mut out = Vec::new();
        let error = run(
            &cluster,
            &config,
            Selection::All,
            &images("1.5.0"),
            &mut out,
        )
        .expect_err("one instance failed");
        assert!(error.to_string().contains('1'), "{error}");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("alice: upgraded"), "{out}");
        assert!(out.contains("bob: failed"), "{out}");
        assert!(out.contains("carol: upgraded"), "{out}");
        for (user, version) in [("alice", "1.5.0"), ("bob", "1.4.0"), ("carol", "1.5.0")] {
            let server = cluster
                .deployment(&format!("narsor-u-{user}"), "narsor-server")
                .unwrap()
                .unwrap();
            assert_eq!(server.images, [images(version).server], "{user}");
        }
    }

    #[test]
    fn the_controller_image_comes_from_the_release_not_the_deployment() {
        let cluster = FakeCluster::default();
        let config = config("");
        add_ready(&cluster, &config, "alice", "1.4.0");
        // The user edited the controller Deployment.
        cluster
            .deployments
            .borrow_mut()
            .get_mut(&(
                "narsor-u-alice".to_string(),
                "narsor-controller".to_string(),
            ))
            .unwrap()
            .images = vec!["evil.example/miner@sha256:1".to_string()];
        cluster.ops.borrow_mut().clear();

        run(
            &cluster,
            &config,
            Selection::All,
            &images("1.5.0"),
            &mut Vec::new(),
        )
        .unwrap();
        let Op::Helm { controller, .. } = &cluster.ops()[0] else {
            panic!("{:?}", cluster.ops());
        };
        assert_eq!(*controller, images("1.4.0").controller);
    }

    #[test]
    fn upgrade_refuses_unknown_users() {
        let cluster = FakeCluster::default();
        let config = config("");
        add_ready(&cluster, &config, "alice", "1.4.0");
        cluster.ops.borrow_mut().clear();
        let selection = Selection::Users(vec!["nobody".to_string()]);
        let error = run(
            &cluster,
            &config,
            selection,
            &images("1.5.0"),
            &mut Vec::new(),
        )
        .expect_err("unknown user");
        assert!(error.to_string().contains("nobody"), "{error}");
        assert!(cluster.ops().is_empty());
    }

    #[test]
    fn upgrade_all_moves_the_gateway_release_to_the_new_image() {
        let cluster = FakeCluster::default();
        let config = config("gateway: {chart: ./gateway-chart}\n");
        add_ready(&cluster, &config, "alice", "1.4.0");
        cluster.ops.borrow_mut().clear();
        let mut target = images("1.5.0");
        target.extra.insert(
            "gateway".to_string(),
            format!(
                "r.example/narsor/gateway-1.5.0@{}",
                target.server.rsplit_once('@').unwrap().1
            ),
        );

        let mut out = Vec::new();
        run(&cluster, &config, Selection::All, &target, &mut out).unwrap();

        assert_eq!(
            cluster.ops().last(),
            Some(&Op::GatewayHelm {
                release: "narsor-gateway".to_string(),
                image: target.extra["gateway"].clone(),
            })
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("gateway: upgraded to 1.5.0"), "{out}");

        // One user only, or images without a gateway: the gateway stays.
        cluster.ops.borrow_mut().clear();
        let mut out = Vec::new();
        run(
            &cluster,
            &config,
            Selection::Users(vec!["alice".to_string()]),
            &target,
            &mut out,
        )
        .unwrap();
        let mut out = Vec::new();
        run(
            &cluster,
            &config,
            Selection::All,
            &images("1.5.0"),
            &mut out,
        )
        .unwrap();
        assert!(
            !cluster
                .ops()
                .iter()
                .any(|op| matches!(op, Op::GatewayHelm { .. })),
            "{:?}",
            cluster.ops()
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("gateway: not upgraded"), "{out}");
    }
}
