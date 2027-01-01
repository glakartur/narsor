//! The commands against the in-memory cluster.

use std::collections::BTreeMap;

use narsor_protocol::api::OwnerMatch;
use narsor_protocol::internal::{
    BootstrapControllerStatus, BootstrapState, BootstrapStatus, OwnerRuleStatus,
};

use serde_json::Value;

use crate::cluster::fake::{FakeCluster, Op};
use crate::cluster::{Acceptance, AcceptedState, Cluster, RegistryEntry};
use crate::config::{AdminConfig, NamespaceMode};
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
        egress_init: image("egress-init"),
        egress_filter: image("egress-filter"),
        extra: BTreeMap::new(),
    }
}

pub(crate) fn status(claimed: bool, state: BootstrapState) -> BootstrapStatus {
    BootstrapStatus {
        claimed,
        claim_code: (!claimed).then(|| "claim-code-1".to_string()),
        controller: Some(BootstrapControllerStatus {
            state,
            detail: Some("the code waits".to_string()),
        }),
        owner_rule: None,
    }
}

/// `instance add` of `user` with subject `User:<user>`, its output in
/// `out`.
pub(crate) fn add_user(
    cluster: &FakeCluster,
    config: &AdminConfig,
    user: &str,
    namespace: Option<&str>,
    version: &str,
    adopt: bool,
    out: &mut Vec<u8>,
) -> crate::Result<()> {
    let subjects = [Subject::parse(&format!("User:{user}")).unwrap()];
    let request = add::AddRequest {
        user,
        namespace,
        subjects: &subjects,
        owner: None,
        images: &images(version),
        adopt,
        accept: &[],
    };
    add::run(cluster, config, &request, out)
}

/// A ready status of an instance with an owner rule in mode `mode`.
pub(crate) fn rule_status(mode: OwnerMatch, bound: bool) -> BootstrapStatus {
    BootstrapStatus {
        claimed: bound,
        claim_code: None,
        owner_rule: Some(OwnerRuleStatus {
            r#match: mode,
            bound,
        }),
        ..status(true, BootstrapState::Ready)
    }
}

/// `instance add` of `user` with `--owner owner`; its output.
pub(crate) fn add_owned(
    cluster: &FakeCluster,
    config: &AdminConfig,
    user: &str,
    owner: &str,
) -> (crate::Result<()>, String) {
    let subjects = [Subject::parse(&format!("User:{user}")).unwrap()];
    let request = add::AddRequest {
        user,
        namespace: None,
        subjects: &subjects,
        owner: Some(owner),
        images: &images("1.4.0"),
        adopt: false,
        accept: &[],
    };
    let mut out = Vec::new();
    let result = add::run(cluster, config, &request, &mut out);
    (result, String::from_utf8(out).unwrap())
}

/// `instance add` of alice in the default namespace, accepting `accept`;
/// its output.
fn add_accepting(cluster: &FakeCluster, accept: &[&str]) -> (crate::Result<()>, String) {
    add_alice(cluster, &config(""), accept)
}

/// [`add_accepting`] with the admin configuration `config`.
fn add_alice(
    cluster: &FakeCluster,
    config: &AdminConfig,
    accept: &[&str],
) -> (crate::Result<()>, String) {
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    let subjects = [Subject::parse("User:alice").unwrap()];
    let accept: Vec<String> = accept.iter().map(|outcome| outcome.to_string()).collect();
    let request = add::AddRequest {
        user: "alice",
        namespace: None,
        subjects: &subjects,
        owner: None,
        images: &images("1.4.0"),
        adopt: false,
        accept: &accept,
    };
    let mut out = Vec::new();
    let result = add::run(cluster, config, &request, &mut out);
    (result, String::from_utf8(out).unwrap())
}

/// Adds `user`'s instance on `cluster`, ready and unclaimed.
pub(crate) fn add_ready(cluster: &FakeCluster, config: &AdminConfig, user: &str, version: &str) {
    cluster.set_status(
        &format!("narsor-u-{user}"),
        status(false, BootstrapState::Ready),
    );
    add_user(cluster, config, user, None, version, false, &mut Vec::new()).expect("add");
}

/// A site profile in namespace mode `mode`, with metadata and manifests.
fn profile(mode: &str) -> AdminConfig {
    config(&format!(
        "namespace:\n  mode: {mode}\n  labels: {{narsor.dev/policy: enforce}}\n  \
         annotations: {{contact: ops@example.com}}\nmanifests: /profile/manifests\n"
    ))
}

fn strings(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn add_applies_the_profile_before_the_chart_and_registers_after_it() {
    let cluster = FakeCluster::default();
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    let mut out = Vec::new();
    add_user(
        &cluster,
        &profile("create"),
        "alice",
        None,
        "1.4.0",
        false,
        &mut out,
    )
    .expect("add");

    assert_eq!(
        cluster.ops()[..7],
        [
            Op::Namespace {
                name: "narsor-u-alice".to_string(),
                labels: strings(&[
                    ("narsor.dev/policy", "enforce"),
                    (crate::cluster::CREATED_BY_LABEL, crate::cluster::CREATED_BY),
                ]),
                annotations: strings(&[("contact", "ops@example.com")]),
            },
            Op::ApplyManifests("narsor-u-alice".to_string()),
            Op::Secret(BOOTSTRAP_SECRET.to_string()),
            Op::Secret(status::GATEWAY_SECRET.to_string()),
            Op::Helm {
                install: true,
                server: images("1.4.0").server,
                controller: images("1.4.0").controller,
            },
            Op::Helm {
                install: false,
                server: images("1.4.0").server,
                controller: images("1.4.0").controller,
            },
            Op::RegistrySet("alice".to_string()),
        ]
    );
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(1));
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("URL:        https://narsor.example.com/u/alice"),
        "{out}"
    );
    assert!(out.contains("Claim code: claim-code-1"), "{out}");
    assert!(out.contains("narsor-cli auth login"), "{out}");
}

#[test]
fn add_into_a_platform_namespace_never_writes_the_namespace() {
    let cluster = FakeCluster::default();
    cluster.foreign_namespace("team-ns");
    cluster.set_status("team-ns", status(false, BootstrapState::Ready));
    add_user(
        &cluster,
        &profile("existing"),
        "alice",
        Some("team-ns"),
        "1.4.0",
        false,
        &mut Vec::new(),
    )
    .expect("add into the platform's namespace");

    let ops = cluster.ops();
    assert!(
        !ops.iter().any(|op| matches!(op, Op::Namespace { .. })),
        "{ops:?}"
    );
    assert_eq!(ops[0], Op::ApplyManifests("team-ns".to_string()));
    assert_eq!(
        cluster.registry().unwrap()["alice"],
        RegistryEntry {
            namespace: "team-ns".to_string(),
            mode: NamespaceMode::Existing,
            accepted: BTreeMap::new(),
        }
    );
    assert_eq!(
        cluster.release_values("narsor-u-alice").unwrap()["namespace"],
        "team-ns"
    );
}

#[test]
fn add_into_an_absent_platform_namespace_fails_before_any_write() {
    let cluster = FakeCluster::default();
    let error = add_user(
        &cluster,
        &profile("existing"),
        "alice",
        Some("team-ns"),
        "1.4.0",
        false,
        &mut Vec::new(),
    )
    .expect_err("absent namespace")
    .to_string();
    assert!(
        error.contains("team-ns") && error.contains("does not exist"),
        "{error}"
    );
    assert!(cluster.ops().is_empty(), "{:?}", cluster.ops());
}

#[test]
fn remove_from_a_platform_namespace_keeps_the_namespace() {
    let cluster = FakeCluster::default();
    cluster.foreign_namespace("team-ns");
    cluster.set_status("team-ns", status(false, BootstrapState::Ready));
    add_user(
        &cluster,
        &profile("existing"),
        "alice",
        Some("team-ns"),
        "1.4.0",
        false,
        &mut Vec::new(),
    )
    .expect("add");
    cluster.ops.borrow_mut().clear();
    let probe = ("team-ns".to_string(), "narsor-doctor-probe-1".to_string());
    cluster.probe_pods.borrow_mut().insert(probe, Value::Null);

    let mut out = Vec::new();
    remove::run(&cluster, "alice", true, false, &mut "".as_bytes(), &mut out).expect("remove");

    assert!(cluster.probe_pods.borrow().is_empty());
    assert_eq!(
        cluster.ops(),
        [
            Op::Uninstall("narsor-u-alice".to_string()),
            Op::DeleteTaskObjects("team-ns".to_string()),
            Op::DeleteCreatedSecrets("team-ns".to_string()),
            Op::DeletePvcs(vec![
                "narsor-server-data".to_string(),
                "narsor-controller-state".to_string(),
            ]),
            Op::RegistryRemove("alice".to_string()),
        ]
    );
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("PVC narsor-server-data"), "{out}");
    assert!(
        cluster
            .read_secret("team-ns", BOOTSTRAP_SECRET, "code")
            .unwrap()
            .is_none(),
        "the Secrets narsor-admin created are gone"
    );
}

#[test]
fn a_rerun_add_keeps_existing_secrets() {
    let cluster = FakeCluster::default();
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    cluster.fail_helm_call.set(Some(1));
    let run = |cluster: &FakeCluster| {
        add_user(
            cluster,
            &config(""),
            "alice",
            None,
            "1.4.0",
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
    assert_eq!(
        cluster.registry().unwrap()["alice"].namespace,
        "narsor-u-alice"
    );
}

#[test]
fn add_on_an_installed_instance_changes_nothing_and_names_upgrade() {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    cluster.ops.borrow_mut().clear();
    let mut out = Vec::new();
    add_user(
        &cluster,
        &config(""),
        "alice",
        None,
        "1.5.0",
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
        let run =
            |out: &mut Vec<u8>| add_user(&cluster, &config(""), "alice", None, "1.4.0", false, out);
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
        assert_eq!(
            cluster.registry().unwrap()["alice"].namespace,
            "narsor-u-alice"
        );
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("Claim code: claim-code-1"));
    }
}

#[test]
fn add_reports_the_last_state_when_the_controller_never_takes_the_lease() {
    let cluster = FakeCluster::default();
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Waiting));
    let error = add_user(
        &cluster,
        &config("ready_timeout_secs: 0\n"),
        "alice",
        None,
        "1.4.0",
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
                Op::Uninstall("narsor-u-alice".to_string()),
                Op::DeleteNamespace("narsor-u-alice".to_string()),
                Op::RegistryRemove("alice".to_string()),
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
    list::run(&cluster, &config, &mut out).expect("list");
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
            "NEXT-WAKE",
            "ACCEPTED"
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
            "2026-12-10T08:00:00Z",
            "-"
        ]
    );
    assert_eq!(
        rows[2],
        ["bob", "narsor-u-bob", "1.3.0", "awake", "no", "-", "-"]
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
fn add_with_an_owner_value_pins_the_rule_and_hands_out_no_claim_code() {
    let cluster = FakeCluster::default();
    let config = config("owner: {claim: email}\n");
    cluster.set_status(
        "narsor-u-alice",
        rule_status(OwnerMatch::FirstBinding, false),
    );
    let (result, out) = add_owned(&cluster, &config, "alice", "alice@example.com");
    result.expect("add");
    let values = cluster.release_values("narsor-u-alice").unwrap();
    assert_eq!(values["owner"]["value"], "alice@example.com");
    assert_eq!(values["owner"]["claim"], "email");
    assert_eq!(values["owner"]["match"], "first_binding");
    assert!(
        out.contains("narsor-cli auth login --server https://narsor.example.com/u/alice"),
        "{out}"
    );
    assert!(!out.contains("export NARSOR_SERVER"), "{out}");
    assert!(!out.contains("Claim code"), "{out}");
    assert!(!out.contains("auth claim"), "{out}");

    // A rerun with another value keeps the installed rule.
    let (result, out) = add_owned(&cluster, &config, "alice", "mallory@example.com");
    result.expect("rerun");
    assert!(out.contains("owner rule stays as installed"), "{out}");
    let values = cluster.release_values("narsor-u-alice").unwrap();
    assert_eq!(values["owner"]["value"], "alice@example.com");

    // Without --owner: the code, and `auth login` asks for it.
    cluster.set_status("narsor-u-bob", status(false, BootstrapState::Ready));
    let mut out = Vec::new();
    add_user(&cluster, &config, "bob", None, "1.4.0", false, &mut out).expect("add");
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("Claim code: claim-code-1"), "{out}");
    assert!(
        out.contains("narsor-cli auth login --server https://narsor.example.com/u/bob"),
        "{out}"
    );
    assert!(!out.contains("auth claim"), "{out}");
}

#[test]
fn list_and_claim_code_show_an_owner_rule() {
    let cluster = FakeCluster::default();
    let config = config("");
    for (user, mode, bound) in [
        ("alice", OwnerMatch::FirstBinding, false),
        ("bob", OwnerMatch::EveryRequest, true),
    ] {
        cluster.set_status(&format!("narsor-u-{user}"), rule_status(mode, bound));
        add_owned(&cluster, &config, user, &format!("{user}@example.com"))
            .0
            .expect("add");
    }
    let mut out = Vec::new();
    list::run(&cluster, &config, &mut out).expect("list");
    let out = String::from_utf8(out).unwrap();
    let claimed = |user: &str| {
        let line = out.lines().find(|line| line.starts_with(user)).unwrap();
        line.split("  ")
            .filter(|cell| !cell.trim().is_empty())
            .nth(4)
            .unwrap()
            .trim()
            .to_string()
    };
    assert_eq!(claimed("alice"), "not yet bound", "{out}");
    assert_eq!(claimed("bob"), "yes", "{out}");

    let mut out = Vec::new();
    claim_code::run(&cluster, "alice", &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().trim(),
        "alice's instance has an owner rule; there is no claim code"
    );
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
    list::run(&cluster, &config, &mut listed).unwrap();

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
    let add = |cluster: &FakeCluster, adopt: bool| {
        cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
        add_user(
            cluster,
            &config(""),
            "alice",
            None,
            "1.4.0",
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
    assert_eq!(
        cluster.registry().unwrap()["alice"].namespace,
        "narsor-u-alice"
    );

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
fn add_refuses_to_adopt_a_namespace_other_than_the_default_one() {
    let cluster = FakeCluster::default();
    cluster.foreign_namespace("team-ns");
    cluster.ops.borrow_mut().clear();

    let error = add_user(
        &cluster,
        &config(""),
        "alice",
        Some("team-ns"),
        "1.4.0",
        true,
        &mut Vec::new(),
    )
    .expect_err("adopting team-ns would let `instance remove` delete it")
    .to_string();

    assert!(
        error.contains("--adopt") && error.contains("team-ns") && error.contains("narsor-u-alice"),
        "{error}"
    );
    assert!(cluster.ops().is_empty(), "{:?}", cluster.ops());
    assert!(cluster.registry().unwrap().is_empty());
}

#[test]
fn the_login_hosts_name_is_refused_for_a_new_instance_and_reported_for_an_old_one() {
    let host_mode = AdminConfig::parse(
        "chart: ./chart\ninstance_url: https://{user}.narsor.example.com\n\
         oidc: {issuer: https://issuer.example, audience: narsor}\n",
    )
    .unwrap();
    let cluster = FakeCluster::default();
    // The instance was there before the login.
    add_ready(&cluster, &host_mode, "auth", "1.4.0");
    let values = serde_json::json!({"login": {"host": "auth.narsor.example.com"}});
    cluster
        .helm_upgrade("narsor-gateway", &values, "gateway", true)
        .unwrap();

    let mut out = Vec::new();
    list::run(&cluster, &host_mode, &mut out).expect("list");
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("Warning: the instance of auth has the address"),
        "{out}"
    );

    cluster.ops.borrow_mut().clear();
    let add = |config: &AdminConfig, user: &str| {
        add_user(
            &cluster,
            config,
            user,
            None,
            "1.4.0",
            false,
            &mut Vec::new(),
        )
    };
    let error = add(&host_mode, "auth").expect_err("reserved").to_string();
    assert!(
        error.contains("auth") && error.contains("login host"),
        "{error}"
    );
    assert!(cluster.ops().is_empty(), "{:?}", cluster.ops());
    add_ready(&cluster, &host_mode, "alice", "1.4.0");
    // In path mode the name takes nobody's address.
    add(&config(""), "auth").expect("path mode reserves no name");
}

#[test]
fn list_goes_on_past_an_instance_it_cannot_read() {
    let cluster = FakeCluster::default();
    let config = config("");
    add_ready(&cluster, &config, "alice", "1.4.0");
    add_ready(&cluster, &config, "bob", "1.4.0");
    cluster.fail_once.set(Some("deployment"));
    let mut out = Vec::new();
    let error = list::run(&cluster, &config, &mut out).expect_err("one row failed");
    assert!(error.to_string().contains('1'), "{error}");
    let out = String::from_utf8(out).unwrap();
    let rows: Vec<Vec<&str>> = out
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows[1],
        ["alice", "narsor-u-alice", "1.4.0", "?", "?", "?", "-"],
        "{out}"
    );
    assert_eq!(
        rows[2],
        ["bob", "narsor-u-bob", "1.4.0", "awake", "no", "-", "-"],
        "{out}"
    );
    assert!(out.contains("alice: deployment: connection lost"), "{out}");
}

/// The report line of `outcome` in `doctor`'s output, its columns
/// separated by one space.
fn report_line(out: &str, outcome: &str) -> String {
    out.lines()
        .find(|line| line.trim_start().starts_with(&format!("{outcome} ")))
        .unwrap_or_else(|| panic!("no {outcome} line in {out}"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_hardening_outcome_the_cluster_misses_holds_the_install_until_accepted() {
    let cluster = FakeCluster::default();
    cluster.contract.borrow_mut().privileged_allowed = true;

    let (result, out) = add_accepting(&cluster, &[]);
    let error = result.expect_err("held").to_string();
    assert!(
        error.contains("no-privileged-pods") && error.contains("0 replicas"),
        "{error}"
    );
    assert!(
        report_line(&out, "no-privileged-pods").contains("not delivered"),
        "{out}"
    );
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(0));
    assert!(cluster.registry().unwrap().is_empty());

    let (result, _) = add_accepting(&cluster, &["no-privileged-pods"]);
    result.expect("accepted");
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(1));
    let accepted = cluster.registry().unwrap()["alice"].accepted.clone();
    assert_eq!(accepted.keys().collect::<Vec<_>>(), ["no-privileged-pods"]);

    let mut out = Vec::new();
    doctor::run(&cluster, &config(""), "alice", &mut out).expect("accepted outcomes pass");
    let out = String::from_utf8(out).unwrap();
    assert!(
        report_line(&out, "no-privileged-pods").contains("(accepted as not delivered 20"),
        "{out}"
    );
}

#[test]
fn storage_that_keeps_task_data_blocks_before_any_write_even_when_accepted() {
    let cluster = FakeCluster::default();
    cluster.contract.borrow_mut().reclaim_policy = "Retain";
    let (result, out) = add_accepting(&cluster, &["task-storage-deletes"]);
    let error = result.expect_err("blocked").to_string();
    assert!(
        error.contains("task-storage-deletes") && error.contains("nothing was written"),
        "{error}"
    );
    assert!(
        report_line(&out, "task-storage-deletes").contains("reclaimPolicy Retain"),
        "{out}"
    );
    assert!(cluster.ops().is_empty(), "{:?}", cluster.ops());
}

#[test]
fn a_backend_configuration_that_breaks_the_rules_fails_before_any_outcome_check() {
    let cluster = FakeCluster::default();
    cluster.contract.borrow_mut().backend_yaml_extra = "run_as_user: 0\n".to_string();
    let (result, out) = add_accepting(&cluster, &[]);
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("must not be 0 (root)"), "{error}");
    assert!(!out.contains("task-storage-deletes"), "{out}");
    assert!(cluster.ops().is_empty(), "{:?}", cluster.ops());
}

#[test]
fn doctor_reports_each_missing_outcome_with_its_reason() {
    let ingress_only = serde_json::json!({
        "metadata": {"name": "narsor-task-ingress"},
        "spec": {
            "podSelector": {"matchLabels": {"app.kubernetes.io/managed-by": "narsor"}},
            "policyTypes": ["Ingress"],
        },
    });
    let small_quota = serde_json::json!({
        "metadata": {"name": "narsor-quota"},
        "spec": {"hard": {"requests.memory": "2048Mi"}},
    });
    type Change = Box<dyn Fn(&mut crate::cluster::fake::FakeContract)>;
    let cases: [(Change, &[(&str, &str)]); 4] = [
        (
            Box::new(|contract| contract.quota_refuses_pods = true),
            &[
                ("no-privileged-pods", "unverified: the unchanged task Pod was refused too: pods \"x\" is forbidden: exceeded quota"),
                ("no-host-path", "unverified: the unchanged task Pod was refused too"),
            ],
        ),
        // A cluster without the volume of the component files is found before
        // the first task.
        (
            Box::new(|contract| contract.component_files_refused = true),
            &[("no-host-path", "unverified: the unchanged task Pod was refused too: admission webhook")],
        ),
        (
            Box::new(move |contract| contract.network_policies = vec![ingress_only.clone()]),
            &[("task-egress-limited", "not delivered")],
        ),
        (
            Box::new(move |contract| contract.quotas = vec![small_quota.clone()]),
            &[("quota-fits-task", "not delivered: ResourceQuota narsor-quota allows requests.memory 2048Mi")],
        ),
    ];
    for (change, expected) in cases {
        let cluster = FakeCluster::default();
        add_ready(&cluster, &config(""), "alice", "1.4.0");
        change(&mut cluster.contract.borrow_mut());

        let mut out = Vec::new();
        let error = doctor::run(&cluster, &config(""), "alice", &mut out)
            .expect_err("an outcome is missing")
            .to_string();
        let out = String::from_utf8(out).unwrap();
        for (outcome, reported) in expected {
            assert!(error.contains(outcome), "{error}");
            assert!(report_line(&out, outcome).contains(reported), "{out}");
        }
    }
}

fn quota(hard: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"metadata": {"name": "narsor-quota"}, "spec": {"hard": hard}})
}

/// A quota that constrains a value refuses each Pod with a container that
/// lacks it. The largest task of the fake instance is 2 CPU and 4 GiB; its
/// egress filter requests 50m CPU and is limited to 200m.
#[test]
fn quota_fits_task_follows_the_defaulting_and_the_quota_of_kubernetes() {
    use serde_json::json;

    const CPU_LIMITS: &str = "values:\n  server: {resources: {limits: {cpu: 500m}}}\n  \
                              controller: {resources: {limits: {cpu: 250m}}}\n";
    let default_limit = json!({
        "metadata": {"name": "narsor-limits"},
        "spec": {"limits": [{
            "type": "Container",
            "default": {"cpu": "1"},
            "defaultRequest": {"cpu": "100m"},
        }]},
    });
    let pod_limit = json!({
        "metadata": {"name": "narsor-pod-limits"},
        "spec": {"limits": [{"type": "Pod", "max": {"cpu": "2100m"}}]},
    });
    // (admin values, quota, LimitRange, reported, not reported)
    let cases = [
        // Every value is set.
        (CPU_LIMITS, json!({"limits.cpu": "2950m"}), None, "quota-fits-task function delivered", ""),
        // The quota fits the task, but not the task with its egress filter.
        (
            CPU_LIMITS,
            json!({"limits.cpu": "2750m"}),
            None,
            "ResourceQuota narsor-quota allows limits.cpu 2750m, but the server, the controller \
             and the largest task with its egress filter need 2950m",
            "",
        ),
        // A missing limit of the containers.
        (
            "",
            json!({"limits.cpu": "9"}),
            None,
            "narsor-server container server: limits.cpu, narsor-controller container controller: limits.cpu",
            "observer-secrets",
        ),
        // A missing limit of the init container only.
        (
            "values:\n  server: {resources: {limits: {cpu: 500m}}, secretsInit: {resources: {limits: {cpu: null}}}}\n  \
             controller: {resources: {limits: {cpu: 250m}}}\n",
            json!({"limits.cpu": "9"}),
            None,
            "narsor-server init container observer-secrets: limits.cpu",
            "container server",
        ),
        // The default of a LimitRange fills the two limits: 1 + 1 + 2 + 0.2 CPU.
        ("", json!({"limits.cpu": "4200m"}), Some(&default_limit), "delivered", "not delivered"),
        (
            "",
            json!({"limits.cpu": "3"}),
            Some(&default_limit),
            "ResourceQuota narsor-quota allows limits.cpu 3, but the server, the controller and the largest task with its egress filter need 4200m",
            "",
        ),
        // The default request of a LimitRange: 100 + 50 + 2000 + 50.
        (
            "values: {server: {resources: {requests: {cpu: null}}}}\n",
            json!({"requests.cpu": "2100m"}),
            Some(&default_limit),
            "need 2200m",
            "",
        ),
        // A limit is also the request: 500 + 50 + 2000 + 50.
        (
            "values:\n  server: {resources: {requests: {cpu: null}, limits: {cpu: 500m}}}\n",
            json!({"cpu": "2500m"}),
            None,
            "ResourceQuota narsor-quota allows cpu 2500m, but the server, the controller and the largest task with its egress filter need 2600m",
            "",
        ),
        // A request without its limit, under the other name of the key.
        (
            "values: {server: {resources: {requests: {cpu: null}}}}\n",
            json!({"cpu": "9"}),
            None,
            "narsor-server container server: requests.cpu",
            "observer-secrets",
        ),
        // An init container above the containers is the demand of the Pod.
        (
            "values: {server: {secretsInit: {resources: {requests: {cpu: 600m}}}}}\n",
            json!({"requests.cpu": "2600m"}),
            None,
            "need 2700m",
            "",
        ),
        // No quota constrains the missing limits.
        ("", json!({"requests.cpu": "2150m"}), None, "delivered", "not delivered"),
        // A LimitRange of a Pod that admits the task, but not the task with
        // its egress filter.
        (
            "",
            json!({}),
            Some(&pod_limit),
            "LimitRange narsor-pod-limits caps a Pod below the largest task with its egress \
             filter (2200m CPU, 4224Mi memory)",
            "",
        ),
    ];
    for (values, hard, limit_range, reported, not_reported) in cases {
        let cluster = FakeCluster::default();
        add_ready(&cluster, &config(values), "alice", "1.4.0");
        {
            let mut contract = cluster.contract.borrow_mut();
            contract.quotas = vec![quota(hard.clone())];
            contract.limit_ranges = limit_range.into_iter().cloned().collect();
        }
        let mut out = Vec::new();
        let result = doctor::run(&cluster, &config(""), "alice", &mut out);
        let out = String::from_utf8(out).unwrap();
        let line = report_line(&out, "quota-fits-task")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(line.contains(reported), "{values}{hard}: {line}");
        assert!(
            not_reported.is_empty() || !line.contains(not_reported),
            "{values}{hard}: {line}"
        );
        assert_eq!(result.is_err(), line.contains("not delivered"), "{line}");
    }
}

#[test]
fn a_rerun_starts_a_held_instance_with_the_corrected_admin_values() {
    let cluster = FakeCluster::default();
    cluster.contract.borrow_mut().quotas = vec![quota(serde_json::json!({"limits.cpu": "4"}))];
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    let add = |values: &str| {
        let config = config(values);
        add_user(
            &cluster,
            &config,
            "alice",
            None,
            "1.4.0",
            false,
            &mut Vec::new(),
        )
    };
    let error = add("").expect_err("held").to_string();
    assert!(error.contains("quota-fits-task"), "{error}");
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(0));

    add("values:\n  server: {resources: {limits: {cpu: 500m}}}\n  \
         controller: {resources: {limits: {cpu: 250m}}}\n")
    .expect("the corrected values fit");
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(1));
    let values = cluster.release_values("narsor-u-alice").unwrap();
    assert_eq!(values["server"]["resources"]["limits"]["cpu"], "500m");
}

/// The chart writes `backend.yaml` only once: smaller task resources in
/// `admin.yaml` do not reach a held instance, so the verdict stays.
#[test]
fn a_rerun_checks_the_task_resources_the_held_instance_has() {
    let cluster = FakeCluster::default();
    cluster.contract.borrow_mut().quotas = vec![quota(serde_json::json!({"requests.cpu": "2"}))];
    cluster.set_status("narsor-u-alice", status(false, BootstrapState::Ready));
    for values in [
        "",
        "values: {backend: {maxResources: {cpuMillicores: 1000}}}\n",
    ] {
        let mut out = Vec::new();
        add_user(
            &cluster,
            &config(values),
            "alice",
            None,
            "1.4.0",
            false,
            &mut out,
        )
        .expect_err("held");
        let out = String::from_utf8(out).unwrap();
        assert!(
            report_line(&out, "quota-fits-task").contains("need 2150m"),
            "{out}"
        );
    }
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(0));
}

/// The outcomes that are checked as the controller.
const CONTROLLER_OUTCOMES: [&str; 4] = [
    "no-privileged-pods",
    "no-host-path",
    "capabilities-only-in-egress-init",
    "controller-protected",
];
const RANCHER_REFUSAL: &str =
    "Error from server (Forbidden): not allowed to impersonate service account";

/// `doctor alice` with `allow_probe_pod`; its result and output.
fn doctor_alice(cluster: &FakeCluster, allow_probe_pod: bool) -> (crate::Result<()>, String) {
    let config = config(&format!("allow_probe_pod: {allow_probe_pod}\n"));
    let mut out = Vec::new();
    let result = doctor::run(cluster, &config, "alice", &mut out);
    (result, String::from_utf8(out).unwrap())
}

/// Alice's ready instance on a cluster that then refuses impersonation.
fn cluster_without_impersonation() -> FakeCluster {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    cluster.contract.borrow_mut().impersonation_refused = Some(RANCHER_REFUSAL);
    cluster
}

fn created_pods(cluster: &FakeCluster) -> Vec<String> {
    let pod = |op| match op {
        Op::CreatePod(name) => Some(name),
        _ => None,
    };
    cluster.ops().into_iter().filter_map(pod).collect()
}

fn drop_protection(cluster: &FakeCluster) {
    let mut contract = cluster.contract.borrow_mut();
    contract.privileged_allowed = true;
    contract.host_path_allowed = true;
    contract.state_pvc_delete_allowed = true;
    contract.net_admin_allowed = true;
}

#[test]
fn doctor_dry_runs_task_pods_from_the_runtime_bundle() {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    cluster.dry_run_pods.borrow_mut().clear();

    doctor_alice(&cluster, false)
        .0
        .expect("every outcome is delivered");

    let pods = cluster.dry_run_pods.borrow();
    assert!(!pods.is_empty());
    for pod in pods.iter() {
        assert_eq!(
            pod["spec"]["containers"][0]["image"],
            images("1.4.0").runtime.as_str(),
            "{pod}"
        );
    }
    let control = &pods[0]["spec"]["initContainers"];
    assert_eq!(control[0]["name"], "egress-init", "{control}");
    assert_eq!(control[0]["image"], images("1.4.0").egress_init.as_str());
    assert_eq!(control[1]["name"], "egress-filter", "{control}");
    assert_eq!(control[1]["image"], images("1.4.0").egress_filter.as_str());
}

/// Alice's instance, ready; `values` are the admin values of `add`.
fn ready_alice(values: &str) -> FakeCluster {
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(values), "alice", "1.4.0");
    cluster
}

const REQUIRED: &str = "values: {taskEgress: {required: true}}\n";

#[test]
fn doctor_finds_net_admin_allowed_in_another_container() {
    // Impersonated, then from a probe Pod.
    for refusal in [None, Some(RANCHER_REFUSAL)] {
        let cluster = ready_alice("");
        cluster.contract.borrow_mut().impersonation_refused = refusal;
        let (result, out) = doctor_alice(&cluster, true);
        result.expect("delivered");
        assert!(
            report_line(&out, "capabilities-only-in-egress-init").contains("hardening delivered"),
            "{out}"
        );

        cluster.contract.borrow_mut().net_admin_allowed = true;
        let (result, out) = doctor_alice(&cluster, true);
        let error = result.expect_err("missing").to_string();
        assert!(
            error.contains("capabilities-only-in-egress-init"),
            "{error}"
        );
        assert!(
            report_line(&out, "capabilities-only-in-egress-init").contains(
                "not delivered: a task Pod with NET_ADMIN in the runner container was accepted"
            ),
            "{out}"
        );
    }
}

#[test]
fn doctor_finds_a_pod_without_the_filter_admitted_when_required() {
    let required = ready_alice(REQUIRED);
    // The unchanged task Pod carries the filter, so it stays admitted.
    let (result, out) = doctor_alice(&required, false);
    result.expect("delivered");
    assert!(
        report_line(&out, "egress-filter-required-enforced").contains("hardening delivered"),
        "{out}"
    );
    assert!(
        report_line(&out, "no-host-path").contains("delivered"),
        "{out}"
    );

    required.contract.borrow_mut().pod_without_filter_allowed = true;
    let (result, out) = doctor_alice(&required, false);
    let error = result.expect_err("missing").to_string();
    assert!(error.contains("egress-filter-required-enforced"), "{error}");
    assert!(
        report_line(&out, "egress-filter-required-enforced")
            .contains("not delivered: a task Pod without the egress filter was accepted"),
        "{out}"
    );

    let not_required = ready_alice("");
    not_required
        .contract
        .borrow_mut()
        .pod_without_filter_allowed = true;
    let (result, out) = doctor_alice(&not_required, false);
    result.expect("not applicable does not hold the install");
    assert!(
        report_line(&out, "egress-filter-required-enforced").contains("not applicable"),
        "{out}"
    );
}

#[test]
fn doctor_finds_that_the_owner_can_delete_the_site_egress_policy() {
    let cluster = ready_alice("");
    let (result, out) = doctor_alice(&cluster, false);
    result.expect("delivered");
    assert!(
        report_line(&out, "site-egress-protected").contains("hardening delivered"),
        "{out}"
    );
    // The report follows the order of the outcomes.
    let reported: Vec<&str> = out
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let all: Vec<&str> = doctor::OutcomeId::ALL.iter().map(|id| id.name()).collect();
    assert_eq!(reported, all, "{out}");

    cluster.contract.borrow_mut().site_egress_delete_allowed = true;
    let (result, out) = doctor_alice(&cluster, false);
    let error = result.expect_err("missing").to_string();
    assert!(
        error.contains("not delivered: site-egress-protected"),
        "{error}"
    );
    assert!(
        report_line(&out, "site-egress-protected").contains(
            "not delivered: a delete of the NetworkPolicy narsor-site-task-egress by the owner \
             User alice was accepted"
        ),
        "{out}"
    );

    // The probe Pod runs as the controller and cannot answer for the owner.
    const USER_REFUSAL: &str = "users \"alice\" is forbidden: User \"bob\" cannot impersonate \
                                resource \"users\" in API group \"\" at the cluster scope";
    {
        let mut contract = cluster.contract.borrow_mut();
        contract.impersonation_refused = Some(RANCHER_REFUSAL);
        contract.owner_impersonation_refused = Some(USER_REFUSAL);
    }
    let (result, out) = doctor_alice(&cluster, true);
    let error = result.expect_err("unverified").to_string();
    assert!(
        error.contains("unverified: site-egress-protected"),
        "{error}"
    );
    let line = report_line(&out, "site-egress-protected");
    assert!(
        line.contains("unverified: ") && line.contains("cannot impersonate resource"),
        "{out}"
    );
}

#[test]
fn a_probe_pod_checks_the_contract_when_impersonation_is_refused() {
    let cluster = FakeCluster::default();
    cluster.contract.borrow_mut().impersonation_refused = Some(RANCHER_REFUSAL);
    let (result, out) = add_alice(&cluster, &config("allow_probe_pod: true\n"), &[]);
    result.expect("every outcome is delivered");
    assert_eq!(cluster.server_replicas("narsor-u-alice"), Some(1));
    let pods = created_pods(&cluster);
    assert_eq!(pods.len(), 1);
    let notice = out.find(&format!("{} in narsor-u-alice", pods[0]));
    assert!(
        notice < out.find("Cluster contract of") && notice.is_some(),
        "{out}"
    );

    drop_protection(&cluster);
    let (result, out) = doctor_alice(&cluster, true);
    let error = result.expect_err("no protection").to_string();
    for outcome in CONTROLLER_OUTCOMES {
        assert!(error.contains(outcome), "{error}");
        assert!(
            report_line(&out, outcome).contains(" not delivered: "),
            "{out}"
        );
    }
    assert!(cluster.probe_pods.borrow().is_empty());
}

#[test]
fn no_probe_pod_is_created_without_consent_or_need() {
    let cluster = cluster_without_impersonation();
    let (result, out) = doctor_alice(&cluster, false);
    result.expect_err("unverified");
    for outcome in CONTROLLER_OUTCOMES {
        let line = report_line(&out, outcome);
        assert!(
            line.contains("unverified: ") && line.contains("allow_probe_pod"),
            "{out}"
        );
    }

    cluster.contract.borrow_mut().impersonation_refused = None;
    doctor_alice(&cluster, true).0.expect("impersonation works");

    // Another error of the first call is no refusal.
    cluster.fail_once.set(Some("can_i"));
    doctor_alice(&cluster, true)
        .0
        .expect("the checks ask again");
    assert_eq!(created_pods(&cluster), Vec::<String>::new());
}

#[test]
fn a_probe_pod_that_cannot_answer_leaves_the_outcomes_unverified_and_is_deleted() {
    type Change = fn(&FakeCluster);
    let cases: [(Change, &str, &[&str]); 4] = [
        (
            |cluster| cluster.contract.borrow_mut().probe_pod_hangs = true,
            "ImagePullBackOff",
            &CONTROLLER_OUTCOMES,
        ),
        (
            |cluster| cluster.contract.borrow_mut().quota_refuses_probe_pod = true,
            "exceeded quota",
            &CONTROLLER_OUTCOMES,
        ),
        (
            |cluster| cluster.contract.borrow_mut().quota_refuses_pods = true,
            "exceeded quota",
            &CONTROLLER_OUTCOMES[..3],
        ),
        (
            |cluster| cluster.fail_once.set(Some("delete_probe_pods")),
            "connection lost",
            &CONTROLLER_OUTCOMES,
        ),
    ];
    for (change, reason, unverified) in cases {
        let cluster = cluster_without_impersonation();
        change(&cluster);
        let (result, out) = doctor_alice(&cluster, true);
        result.expect_err(reason);
        for outcome in CONTROLLER_OUTCOMES {
            let line = report_line(&out, outcome);
            let found = line.contains("unverified: ") && line.contains(reason);
            assert_eq!(found, unverified.contains(&outcome), "{reason}: {out}");
        }
        assert!(cluster.probe_pods.borrow().is_empty(), "{reason}");
    }
}

#[test]
fn a_probe_pod_never_runs_an_image_without_a_digest() {
    let cluster = cluster_without_impersonation();
    cluster
        .releases
        .borrow_mut()
        .get_mut("narsor-u-alice")
        .unwrap()
        .1["images"]["server"] = "r.example/narsor/server:latest".into();
    let (result, out) = doctor_alice(&cluster, true);
    result.expect_err("unverified");
    assert!(
        report_line(&out, "no-host-path").contains("not pinned by digest"),
        "{out}"
    );
    assert!(created_pods(&cluster).is_empty());
}

#[test]
fn a_probe_pod_that_stayed_is_reported_and_removed_by_the_next_run() {
    let cluster = cluster_without_impersonation();
    cluster.fail_once.set(Some("delete_pod"));
    let (result, out) = doctor_alice(&cluster, true);
    result.expect("the answers count");
    let stayed = created_pods(&cluster).remove(0);
    assert!(
        out.contains(&format!("cannot delete the probe Pod {stayed}")),
        "{out}"
    );
    assert_eq!(cluster.probe_pods.borrow().len(), 1);

    doctor_alice(&cluster, true).0.expect("delivered");
    assert!(cluster.probe_pods.borrow().is_empty());
}

/// Alice's instance with `no-host-path` accepted as `state`.
fn accept_host_path(cluster: &FakeCluster, state: AcceptedState) {
    let acceptance = Acceptance {
        at: "2026-12-12T10:00:00Z".to_string(),
        state,
    };
    let mut registry = cluster.registry.borrow_mut();
    let entry = registry.get_mut("alice").unwrap();
    entry.accepted = [("no-host-path".to_string(), acceptance)].into();
}

#[test]
fn an_acceptance_covers_only_what_the_operator_saw() {
    use AcceptedState::{NotDelivered, Unverified};
    for (accepted, found, passes) in [
        (Unverified, Unverified, true),
        (Unverified, NotDelivered, false),
        (NotDelivered, Unverified, true),
        (NotDelivered, NotDelivered, true),
    ] {
        let cluster = FakeCluster::default();
        add_ready(&cluster, &config(""), "alice", "1.4.0");
        accept_host_path(&cluster, accepted);
        {
            let mut contract = cluster.contract.borrow_mut();
            contract.host_path_allowed = found == NotDelivered;
            contract.quota_refuses_pods = found == Unverified;
        }
        // The quota also hides no-privileged-pods; look at no-host-path.
        let (result, out) = doctor_alice(&cluster, false);
        let error = result
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert_eq!(
            !error.contains("no-host-path"),
            passes,
            "{accepted} {found}: {error}"
        );
        let only = if passes { "" } else { "only " };
        let shown = format!("(accepted {only}as {accepted} 2026-12-12T10:00:00Z)");
        assert!(report_line(&out, "no-host-path").contains(&shown), "{out}");
    }
}

#[test]
fn accepting_again_records_a_wider_state_and_never_a_narrower_one() {
    let accepted = |cluster: &FakeCluster| {
        cluster.registry().unwrap()["alice"].accepted["no-host-path"].clone()
    };
    let cluster = FakeCluster::default();
    add_ready(&cluster, &config(""), "alice", "1.4.0");
    accept_host_path(&cluster, AcceptedState::Unverified);
    cluster.contract.borrow_mut().host_path_allowed = true;

    let (result, _) = add_accepting(&cluster, &[]);
    let error = result.expect_err("not covered").to_string();
    assert!(error.contains("not delivered: no-host-path;"), "{error}");
    assert_eq!(accepted(&cluster).state, AcceptedState::Unverified);

    let (result, out) = add_accepting(&cluster, &["no-host-path"]);
    result.expect("accepted again");
    assert!(
        out.contains(
            "no-host-path was accepted as unverified; it is now accepted as not delivered"
        ),
        "{out}"
    );
    let wider = accepted(&cluster);
    assert_eq!(wider.state, AcceptedState::NotDelivered);
    assert_ne!(wider.at, "2026-12-12T10:00:00Z");

    cluster.contract.borrow_mut().quota_refuses_pods = true;
    let (result, _) = add_accepting(
        &cluster,
        &[
            "no-host-path",
            "no-privileged-pods",
            "capabilities-only-in-egress-init",
        ],
    );
    result.expect("covered");
    assert_eq!(accepted(&cluster), wider);

    let mut out = Vec::new();
    list::run(&cluster, &config(""), &mut out).expect("list");
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("no-host-path:not-delivered,no-privileged-pods:unverified"),
        "{out}"
    );
}

#[test]
fn a_stopped_add_names_both_states_and_shows_no_acceptance_it_did_not_record() {
    let cluster = cluster_without_impersonation();
    cluster.contract.borrow_mut().network_policies.clear();
    let (result, out) = add_accepting(&cluster, &["no-host-path"]);
    let error = result.expect_err("stopped").to_string();
    for part in [
        "not delivered: task-egress-limited;",
        "unverified: no-privileged-pods, capabilities-only-in-egress-init, controller-protected, \
         site-egress-protected;",
        // This run did not record no-host-path: the next one needs it too.
        "--accept no-host-path`",
    ] {
        assert!(error.contains(part), "{error}");
    }
    assert!(!out.contains("(accepted"), "{out}");
}
