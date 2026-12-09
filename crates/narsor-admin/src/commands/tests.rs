//! The commands against the in-memory cluster.

use std::collections::BTreeMap;

use narsor_protocol::internal::{BootstrapControllerStatus, BootstrapState, BootstrapStatus};

use crate::cluster::fake::{FakeCluster, Op};
use crate::cluster::Cluster;
use crate::config::AdminConfig;
use crate::images::ImageSet;
use crate::values::{Subject, BOOTSTRAP_SECRET};

use super::*;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

pub(crate) fn config(extra: &str) -> AdminConfig {
    AdminConfig::parse(&format!(
        "chart: ./chart\ninstance_url: https://narsor.example.com/u/{{user}}\n\
         oidc: {{issuer: https://issuer.example, audience: narsor}}\n{extra}"
    ))
    .unwrap()
}

pub(crate) fn images(version: &str) -> ImageSet {
    let image = |name: &str| format!("r.example/narsor/{name}-{version}@{DIGEST}");
    ImageSet {
        version: version.to_string(),
        server: image("server"),
        controller: image("controller"),
        runtime: image("runtime"),
        task_base: image("task-base"),
        extra: BTreeMap::new(),
    }
}

pub(crate) fn status(claimed: bool, state: BootstrapState) -> BootstrapStatus {
    BootstrapStatus {
        claimed,
        claim_code: (!claimed).then(|| "claim-code-1".to_string()),
        controller: Some(BootstrapControllerStatus {
            backend: "k8s".to_string(),
            state,
            detail: Some("the code waits".to_string()),
        }),
    }
}

/// Adds `user`'s instance on `cluster`, ready and unclaimed.
pub(crate) fn add_ready(cluster: &FakeCluster, config: &AdminConfig, user: &str, version: &str) {
    cluster.set_status(
        &format!("narsor-u-{user}"),
        status(false, BootstrapState::Ready),
    );
    let subjects = [Subject::parse(&format!("User:{user}")).unwrap()];
    add::run(
        cluster,
        config,
        user,
        &subjects,
        &images(version),
        false,
        &mut Vec::new(),
    )
    .expect("add");
}

#[test]
fn add_prepares_secrets_before_the_chart_and_registers_after_it() {
    let cluster = FakeCluster::default();
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    let mut out = Vec::new();
    let subjects = [Subject::parse("User:alice").unwrap()];
    add::run(
        &cluster,
        &config(""),
        "alice",
        &subjects,
        &images("1.4.0"),
        false,
        &mut out,
    )
    .expect("add");

    let ops = cluster.ops();
    assert_eq!(
        ops[..7],
        [
            Op::Namespace("narsor-u-alice".to_string()),
            Op::Secret(BOOTSTRAP_SECRET.to_string()),
            Op::Secret(status::GATEWAY_SECRET.to_string()),
            Op::AdmissionParams,
            Op::Helm {
                install: true,
                server: images("1.4.0").server,
                controller: images("1.4.0").controller,
            },
            Op::RegistrySet("alice".to_string()),
            Op::Rollout("narsor-server".to_string()),
        ]
    );
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("URL:        https://narsor.example.com/u/alice"),
        "{out}"
    );
    assert!(out.contains("Claim code: claim-code-1"), "{out}");
    assert!(out.contains("narsor-cli auth claim claim-code-1"), "{out}");
    assert!(out.contains("network_policies_enforced"), "{out}");
}

#[test]
fn a_rerun_add_keeps_existing_secrets() {
    let cluster = FakeCluster::default();
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    cluster.fail_helm_call.set(Some(1));
    let subjects = [Subject::parse("User:alice").unwrap()];
    let run = |cluster: &FakeCluster| {
        add::run(
            cluster,
            &config(""),
            "alice",
            &subjects,
            &images("1.4.0"),
            false,
            &mut Vec::new(),
        )
    };
    assert!(run(&cluster).is_err());
    assert!(cluster.registry().unwrap().is_empty());
    let code = cluster
        .read_secret("narsor-u-alice", BOOTSTRAP_SECRET, "code")
        .unwrap();
    assert!(code.is_some());

    run(&cluster).expect("the rerun finishes the instance");
    assert_eq!(
        cluster
            .read_secret("narsor-u-alice", BOOTSTRAP_SECRET, "code")
            .unwrap(),
        code
    );
    assert_eq!(cluster.registry().unwrap()["alice"], "narsor-u-alice");
}

#[test]
fn add_on_an_installed_instance_changes_nothing_and_names_upgrade() {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    cluster.ops.borrow_mut().clear();
    let subjects = [Subject::parse("User:bob").unwrap()];
    let mut out = Vec::new();
    add::run(
        &cluster,
        &config(""),
        "alice",
        &subjects,
        &images("1.5.0"),
        false,
        &mut out,
    )
    .expect("an installed instance is reported again");
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("upgrade"), "{out}");
    assert!(out.contains("Claim code: claim-code-1"), "{out}");
    assert!(
        cluster
            .ops()
            .iter()
            .all(|op| matches!(op, Op::Rollout(_) | Op::RegistrySet(_))),
        "{:?}",
        cluster.ops()
    );
}

#[test]
fn a_rerun_after_the_chart_finishes_what_add_left() {
    for failing in ["registry_set", "rollout_status"] {
        let cluster = FakeCluster::default();
        cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
        let subjects = [Subject::parse("User:alice").unwrap()];
        let run = |out: &mut Vec<u8>| {
            add::run(
                &cluster,
                &config(""),
                "alice",
                &subjects,
                &images("1.4.0"),
                false,
                out,
            )
        };
        cluster.fail_once.set(Some(failing));
        assert!(run(&mut Vec::new()).is_err(), "{failing}");
        cluster.ops.borrow_mut().clear();

        let mut out = Vec::new();
        run(&mut out).unwrap_or_else(|error| panic!("{failing}: the rerun failed: {error}"));
        assert!(
            !cluster.ops().iter().any(|op| matches!(op, Op::Helm { .. })),
            "{failing}: {:?}",
            cluster.ops()
        );
        assert_eq!(cluster.registry().unwrap()["alice"], "narsor-u-alice");
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("Claim code: claim-code-1"));
    }
}

#[test]
fn add_reports_the_last_state_when_the_controller_never_takes_the_lease() {
    let cluster = FakeCluster::default();
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Waiting));
    let subjects = [Subject::parse("User:alice").unwrap()];
    let error = add::run(
        &cluster,
        &config("ready_timeout_secs: 0\n"),
        "alice",
        &subjects,
        &images("1.4.0"),
        false,
        &mut Vec::new(),
    )
    .expect_err("never ready")
    .to_string();
    assert!(error.contains("waiting"), "{error}");
    assert!(error.contains("the code waits"), "{error}");
    assert!(error.contains("deploy/narsor-controller"), "{error}");
}

#[test]
fn remove_needs_the_user_name() {
    for (input, yes, removed) in [
        ("bob\n", false, false),
        ("alice\n", false, true),
        ("", true, true),
    ] {
        let cluster = FakeCluster::default();
        add_ready(&cluster, &config(""), "alice", "1.4.0");
        cluster.ops.borrow_mut().clear();
        let mut out = Vec::new();
        let result = remove::run(
            &cluster,
            "alice",
            yes,
            true,
            &mut input.as_bytes(),
            &mut out,
        );
        let expected = if removed {
            vec![
                Op::RegistryRemove("alice".to_string()),
                Op::Uninstall("narsor-u-alice".to_string()),
                Op::DeleteNamespace("narsor-u-alice".to_string()),
            ]
        } else {
            Vec::new()
        };
        assert_eq!(result.is_ok(), removed, "{input:?}");
        assert_eq!(cluster.ops(), expected, "{input:?}");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("PVC narsor-server-data (10Gi)"), "{out}");
    }
}

#[test]
fn remove_without_a_terminal_needs_yes() {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    cluster.ops.borrow_mut().clear();
    let result = remove::run(
        &cluster,
        "alice",
        false,
        false,
        &mut "alice\n".as_bytes(),
        &mut Vec::new(),
    );
    assert!(result.unwrap_err().to_string().contains("--yes"));
    assert!(cluster.ops().is_empty());
}

#[test]
fn list_shows_sleep_and_claim() {
    let cluster = FakeCluster::default();
    let config = config("");
    add_ready(&cluster, &config, "alice", "1.4.0");
    add_ready(&cluster, &config, "bob", "1.3.0");
    cluster.set_replicas("narsor-u-alice", 0);
    cluster.gateway.borrow_mut().insert(
        "narsor-u-alice".to_string(),
        BTreeMap::from([("wake-at".to_string(), "2026-12-10T08:00:00Z".to_string())]),
    );
    let mut out = Vec::new();
    list::run(&cluster, &mut out).expect("list");
    let out = String::from_utf8(out).unwrap();
    let rows: Vec<Vec<&str>> = out
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows[0],
        [
            "USER",
            "NAMESPACE",
            "VERSION",
            "STATE",
            "CLAIMED",
            "NEXT-WAKE"
        ]
    );
    assert_eq!(
        rows[1],
        [
            "alice",
            "narsor-u-alice",
            "1.4.0",
            "asleep",
            "yes",
            "2026-12-10T08:00:00Z"
        ]
    );
    assert_eq!(
        rows[2],
        ["bob", "narsor-u-bob", "1.3.0", "awake", "no", "-"]
    );
}

#[test]
fn claim_code_prints_the_code_until_claimed() {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    let mut out = Vec::new();
    claim_code::run(&cluster, "alice", &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap().trim(), "claim-code-1");

    cluster.set_status("narsor-u-alice", status(true, BootstrapState::Ready));
    let mut out = Vec::new();
    claim_code::run(&cluster, "alice", &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("alice has claimed the instance"));
}

#[test]
fn instance_text_reaches_the_terminal_without_control_characters() {
    let cluster = FakeCluster::default();
    let config = config("");
    add_ready(&cluster, &config, "alice", "1.4.0");
    cluster.set_replicas("narsor-u-alice", 0);
    cluster.gateway.borrow_mut().insert(
        "narsor-u-alice".to_string(),
        BTreeMap::from([("wake-at".to_string(), "\u{1b}]0;owned\u{7}".to_string())]),
    );
    cluster
        .releases
        .borrow_mut()
        .get_mut("narsor-u-alice")
        .unwrap()
        .0
        .description = "narsor \u{9b}2J".to_string();
    let mut listed = Vec::new();
    list::run(&cluster, &mut listed).unwrap();

    add_ready(&cluster, &config, "bob", "1.4.0");
    let mut evil = status(false, BootstrapState::Ready);
    evil.claim_code = Some("code\u{1b}[2J\r\n".to_string());
    cluster.set_status("narsor-u-bob", evil);
    let mut code = Vec::new();
    claim_code::run(&cluster, "bob", &mut code).unwrap();

    for out in [listed, code] {
        let out = String::from_utf8(out).unwrap();
        let body = out.trim_end_matches('\n');
        assert!(
            !body.chars().any(|c| c != '\n' && c.is_control()),
            "{out:?}"
        );
        assert!(out.contains("\\x1b"), "{out:?}");
    }
}

#[test]
fn add_never_adopts_foreign_objects_unless_asked() {
    let subjects = [Subject::parse("User:alice").unwrap()];
    let add = |cluster: &FakeCluster, adopt: bool| {
        cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
        add::run(
            cluster,
            &config(""),
            "alice",
            &subjects,
            &images("1.4.0"),
            adopt,
            &mut Vec::new(),
        )
    };

    // A Namespace narsor-admin did not create.
    let cluster = FakeCluster::default();
    cluster.foreign_namespace("narsor-u-alice");
    let error = add(&cluster, false)
        .expect_err("foreign namespace")
        .to_string();
    assert!(
        error.contains("narsor-u-alice") && error.contains("--adopt"),
        "{error}"
    );
    assert!(cluster.ops().is_empty());
    add(&cluster, true).expect("--adopt takes the namespace over");
    assert_eq!(cluster.registry().unwrap()["alice"], "narsor-u-alice");

    // A Secret narsor-admin did not create, in its own Namespace.
    let cluster = FakeCluster::default();
    add(&cluster, false).expect("fresh");
    cluster.releases.borrow_mut().clear();
    cluster.foreign_secret("narsor-u-alice", BOOTSTRAP_SECRET, "code", "planted");
    cluster.ops.borrow_mut().clear();
    let error = add(&cluster, false)
        .expect_err("foreign secret")
        .to_string();
    assert!(
        error.contains(BOOTSTRAP_SECRET) && error.contains("--adopt"),
        "{error}"
    );
    assert!(cluster.ops().is_empty());
    add(&cluster, true).expect("--adopt keeps the secret");
    assert_eq!(
        cluster
            .read_secret("narsor-u-alice", BOOTSTRAP_SECRET, "code")
            .unwrap()
            .as_deref(),
        Some("planted")
    );

    // A rerun over its own objects needs no --adopt.
    let cluster = FakeCluster::default();
    cluster.fail_helm_call.set(Some(1));
    assert!(add(&cluster, false).is_err());
    add(&cluster, false).expect("the rerun is idempotent");
}

#[test]
fn list_goes_on_past_an_instance_it_cannot_read() {
    let cluster = FakeCluster::default();
    let config = config("");
    add_ready(&cluster, &config, "alice", "1.4.0");
    add_ready(&cluster, &config, "bob", "1.4.0");
    cluster.fail_once.set(Some("deployment"));
    let mut out = Vec::new();
    let error = list::run(&cluster, &mut out).expect_err("one row failed");
    assert!(error.to_string().contains('1'), "{error}");
    let out = String::from_utf8(out).unwrap();
    let rows: Vec<Vec<&str>> = out
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows[1],
        ["alice", "narsor-u-alice", "1.4.0", "?", "?", "?"],
        "{out}"
    );
    assert_eq!(
        rows[2],
        ["bob", "narsor-u-bob", "1.4.0", "awake", "no", "-"],
        "{out}"
    );
    assert!(out.contains("alice: deployment: connection lost"), "{out}");
}
