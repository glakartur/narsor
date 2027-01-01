//! The server's configuration step: every rule between its settings, the
//! local controller's configuration it depends on, and what it hands that
//! controller (R7, R8, R21, R26).
//!
//! The environment is a map handed in, never the process's own.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use narsor_engine::config::cascade::ConfigCascade;
use narsor_engine::config::resolve::{resolve_with, Environment, Flags, Resolved};
use narsor_engine::config::{legacy, local_controller, Scope, SettingKey, Source};
use narsor_engine::controller_protocol::SlotReleaseTimings;
use narsor_engine::runner::HomeMode;
use narsor_server::child_process::variables_to_remove;
use narsor_server::settings::configure;

/// A configuration file in a temporary directory that deletes itself.
struct ConfigFile {
    dir: PathBuf,
}

impl ConfigFile {
    fn new(contents: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("narsor-server-config-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create the directory");
        fs::write(dir.join("config.yaml"), contents).expect("write the file");
        Self { dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("config.yaml")
    }

    fn resolve(&self, scope: Scope, env: &Environment) -> Resolved {
        let cascade = ConfigCascade::with_dirs(Some(self.path()), None, None);
        resolve_with(&Flags::default(), env, &cascade, scope)
    }

    /// The server's problems, empty when it would start.
    fn server_problems(&self, env: &[(&str, &str)]) -> Vec<String> {
        let env = environment(env);
        match configure(&self.resolve(Scope::SERVER, &env), &env) {
            Ok(_) => Vec::new(),
            Err(problems) => problems.iter().map(ToString::to_string).collect(),
        }
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn environment(pairs: &[(&str, &str)]) -> Environment {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn assert_names(problems: &[String], paths: &[&str]) {
    let all = problems.join("\n");
    for path in paths {
        assert!(all.contains(path), "{path} missing from:\n{all}");
    }
}

#[test]
fn network_mode_names_every_missing_setting_by_its_path_at_once() {
    // AE1.
    let network = ConfigFile::new("server:\n  mode: network\n");
    assert_names(
        &network.server_problems(&[]),
        &[
            "server.oidc.issuer",
            "server.oidc.audience",
            "server.tls.termination",
            "server.tls.trusted_proxies",
            "server.controller",
        ],
    );

    let trusted = ConfigFile::new("server:\n  mode: trusted\n");
    assert_eq!(trusted.server_problems(&[]), Vec::<String>::new());
}

#[test]
fn an_observer_worker_that_could_not_run_is_refused_before_anything_starts() {
    // AE2, and network mode's need for a URL.
    for (observer, mode, expected) in [
        (
            "script_user: scripts\n    insecure_same_user: true",
            "trusted",
            "contradict",
        ),
        (
            "secrets_dir: /etc/secrets",
            "trusted",
            "server.observer.script_user",
        ),
        (
            "script_user: scripts",
            "network",
            "server.observer.server_url",
        ),
    ] {
        let file = ConfigFile::new(&format!(
            "server:\n  mode: {mode}\n  observer:\n    enabled: true\n    {observer}\n"
        ));
        let problems = file.server_problems(&[]);
        assert_names(&problems, &[expected]);
    }
}

#[test]
fn an_observer_worker_needs_no_url_when_the_internal_listener_serves_it() {
    let file = ConfigFile::new(
        "server:\n  mode: network\n  oidc:\n    issuer: https://issuer.example\n    \
         audience: narsor\n  tls:\n    termination: proxy\n    trusted_proxies: \
         [10.0.0.0/8]\n  internal:\n    bind: 127.0.0.1:8081\n  controller: external\n  \
         observer:\n    enabled: true\n    insecure_same_user: true\n",
    );
    assert_eq!(file.server_problems(&[]), Vec::<String>::new());
}

#[test]
fn task_image_observer_placement_needs_no_server_script_user_or_url() {
    let file = ConfigFile::new(
        "server:\n  mode: network\n  oidc:\n    issuer: https://issuer.example\n    \
         audience: narsor\n  tls:\n    termination: proxy\n    trusted_proxies: \
         [10.0.0.0/8]\n  controller: external\n  observer:\n    enabled: true\n    \
         placement: task_image\n",
    );
    assert_eq!(file.server_problems(&[]), Vec::<String>::new());
}

#[test]
fn a_broken_section_stops_its_own_binary_and_the_server_that_starts_its_controller() {
    // AE3: the CLI and the runner do not read either section; the server
    // reads its own and checks the controller's before it binds (R21).
    let file =
        ConfigFile::new("server:\n  mode: netwrk\ncontroller:\n  local:\n    home: everywhere\n");
    for scope in [Scope::CLI, Scope::RUNNER, Scope::WEB] {
        let resolved = file.resolve(scope, &Environment::new());
        assert!(resolved.is_ok(), "{scope:?}: {:?}", resolved.errors());
    }
    assert_names(
        &file.server_problems(&[]),
        &["server.mode", "controller.local.home"],
    );

    // The controller's variables count, since the controller gets them.
    let clean = ConfigFile::new("server:\n  mode: trusted\n");
    assert_names(
        &clean.server_problems(&[("NARSOR_CONTROLLER__LOCAL__HOME", "everywhere")]),
        &["NARSOR_CONTROLLER__LOCAL__HOME"],
    );
}

#[test]
fn docker_mode_with_a_host_home_somebody_set_stops_the_server_that_starts_its_controller() {
    let docker = ConfigFile::new("controller:\n  local:\n    mode: docker\n");
    assert_eq!(docker.server_problems(&[]), Vec::<String>::new());
    assert_names(
        &docker.server_problems(&[("NARSOR_CONTROLLER__LOCAL__HOME", "host")]),
        &["controller.local.mode", "controller.local.home"],
    );
}

#[test]
fn the_controller_gets_the_winning_file_and_only_its_own_sections_variables() {
    let prefixes = local_controller::forwarded_prefixes();
    let names = [
        "NARSOR_CONTROLLER__LOCAL__HOME",
        "NARSOR_GLOBAL__LOG_LEVEL",
        "NARSOR_WEB__BIND",
        "NARSOR_TOKEN",
        "NARSOR_CONTROLLER_CREDENTIAL_FILE",
        "PATH",
    ]
    .map(OsString::from);
    assert_eq!(
        variables_to_remove(names, &prefixes),
        [
            "NARSOR_WEB__BIND",
            "NARSOR_TOKEN",
            "NARSOR_CONTROLLER_CREDENTIAL_FILE"
        ]
        .map(OsString::from)
    );

    // What the controller then reads from a server with no file and
    // NARSOR_CONTROLLER__LOCAL__HOME=private.
    let controller = local_controller::resolve(
        None,
        &environment(&[
            ("NARSOR_CONTROLLER__LOCAL__HOME", "private"),
            ("NARSOR_WEB__BIND", "bad"),
        ]),
    );
    assert!(controller.is_ok(), "{:?}", controller.errors());
    assert_eq!(controller.local_harness_home().mode, HomeMode::Private);
    assert_eq!(
        controller.source(SettingKey::LocalHome),
        &Source::Env("NARSOR_CONTROLLER__LOCAL__HOME".to_string())
    );

    assert_eq!(
        local_controller::config_args(Some(Path::new("/etc/narsor/config.yaml"))),
        ["--config", "/etc/narsor/config.yaml"].map(OsString::from)
    );
    assert_eq!(
        local_controller::config_args(None),
        [OsString::from("--no-config")]
    );
}

#[test]
fn old_flat_names_are_ignored_and_named_in_one_warning() {
    // R26, with AE4/AE7 still true: nothing is refused.
    let file = ConfigFile::new("server_mode: network\nserver:\n  bind: 127.0.0.1:0\n");
    let env = environment(&[("NARSOR_OIDC_ISSUER", "https://issuer.example")]);
    let resolved = file.resolve(Scope::SERVER, &env);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(resolved.text(SettingKey::ServerMode), Some("trusted"));

    let warning = legacy::warning(&resolved, &env).expect("a warning");
    for named in [
        "server_mode",
        "server.mode",
        "NARSOR_OIDC_ISSUER",
        "NARSOR_SERVER__OIDC__ISSUER",
    ] {
        assert!(warning.contains(named), "{named} missing from: {warning}");
    }

    let migrated = ConfigFile::new("server:\n  mode: trusted\n");
    let env = environment(&[("NARSOR_SERVER__MODE", "trusted"), ("NARSOR_TOKEN", "t")]);
    assert_eq!(
        legacy::warning(&migrated.resolve(Scope::SERVER, &env), &env),
        None
    );
}

#[test]
fn bootstrap_settings_are_checked_together() {
    let network = network_with_oidc("");
    const TRUSTED: &str = "server:\n  mode: trusted\n";
    let code_file = "server.bootstrap_enrollment.code_file";
    for (base, settings, expected) in [
        (network.as_str(), "code_file: /x", None),
        (network.as_str(), "name: n\n    code_file: /x", None),
        (network.as_str(), "name: n", Some(code_file)),
        (TRUSTED, "code_file: /x", Some(code_file)),
    ] {
        let file = ConfigFile::new(&format!("{base}  bootstrap_enrollment:\n    {settings}\n"));
        let problems = file.server_problems(&[]);
        match expected {
            None => assert_eq!(problems, Vec::<String>::new(), "{settings}"),
            Some(path) => {
                assert_eq!(problems.len(), 1, "{settings}: {problems:?}");
                assert_names(&problems, &[path]);
            }
        }
    }
}

#[test]
fn removed_backend_settings_are_ignored_silently() {
    let file = ConfigFile::new(
        "server:\n  defaults:\n    backend: k8s\n    profile: default\n  \
         bootstrap_enrollment:\n    backend: k8s\n",
    );
    let env = environment(&[("NARSOR_SERVER__DEFAULTS__BACKEND", "k8s")]);
    let resolved = file.resolve(Scope::SERVER, &env);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert!(
        configure(&resolved, &env).is_ok(),
        "a removed key never stops the server"
    );
    assert_eq!(legacy::warning(&resolved, &env), None, "nor is it named");
}

#[test]
fn slot_periods_come_from_the_server_configuration_within_one_second_and_one_day() {
    let grace = "server.slot_release_grace_secs";
    let set =
        ConfigFile::new("server:\n  slot_release_grace_secs: 42\n  usage_wait_margin_secs: 2m\n");
    let resolved = set.resolve(Scope::SERVER, &Environment::new());
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    let timings = SlotReleaseTimings::from_config(&resolved);
    assert_eq!(timings.grace, Duration::from_secs(42));
    assert_eq!(timings.usage_wait_margin, Duration::from_secs(120));
    assert_eq!(
        timings.read_extension,
        SlotReleaseTimings::default().read_extension,
        "a period nothing sets keeps its default"
    );

    for written in ["0", "86401", "none", "~"] {
        let file = ConfigFile::new(&format!("server:\n  slot_release_grace_secs: {written}\n"));
        let problems = file.server_problems(&[]);
        assert_eq!(problems.len(), 1, "{written}: {problems:?}");
        assert_names(&problems, &[grace, "between 1 and 86400 seconds"]);
    }
    let problems =
        ConfigFile::new("").server_problems(&[("NARSOR_SERVER__SLOT_READER_IDLE_SECS", "0")]);
    assert_names(&problems, &["server.slot_reader_idle_secs"]);
}

/// What the server decided about its controller, or the paths its problems
/// name.
#[derive(Debug, PartialEq)]
enum ControllerOutcome {
    /// `server.controller: external`: the server starts no controller.
    External,
    /// The server starts its own local controller, as a network server's
    /// or not, in the process mode with the consent or not.
    Local {
        network_server: bool,
        process_mode: bool,
    },
    /// Refused, naming this setting.
    Refused(&'static str),
}

fn controller_outcome(contents: &str) -> ControllerOutcome {
    let file = ConfigFile::new(contents);
    let env = Environment::new();
    match configure(&file.resolve(Scope::SERVER, &env), &env) {
        Ok(settings) => match settings.local_controller {
            None => ControllerOutcome::External,
            Some(plan) => ControllerOutcome::Local {
                network_server: plan.network_server,
                process_mode: plan.process_mode,
            },
        },
        Err(problems) => {
            let all = problems.iter().map(ToString::to_string).collect::<Vec<_>>();
            assert_eq!(all.len(), 1, "{contents}: {all:?}");
            let path = [
                "server.controller",
                "controller.local.insecure_process_mode",
            ]
            .into_iter()
            .find(|path| all[0].contains(path))
            .unwrap_or_else(|| panic!("{contents}: {all:?}"));
            ControllerOutcome::Refused(path)
        }
    }
}

#[test]
fn server_controller_decides_which_controller_runs_the_tasks() {
    let network = |controller: &str, local: &str| {
        format!(
            "{}{controller}controller:\n  local:\n    home: private\n{local}",
            network_without_controller("")
        )
    };
    let docker_child = ControllerOutcome::Local {
        network_server: true,
        process_mode: false,
    };
    for (case, contents, expected) in [
        (
            "a trusted server defaults to its own controller, in its built-in mode",
            "server:\n  mode: trusted\n".to_string(),
            ControllerOutcome::Local {
                network_server: false,
                process_mode: false,
            },
        ),
        (
            "a trusted server refuses external",
            "server:\n  mode: trusted\n  controller: external\n".to_string(),
            ControllerOutcome::Refused("server.controller"),
        ),
        (
            "a network server has no default",
            network("", ""),
            ControllerOutcome::Refused("server.controller"),
        ),
        (
            "AE1: a network server's own controller runs tasks in Docker by default",
            network("  controller: local\n", ""),
            docker_child,
        ),
        (
            "AE2: the process mode needs the consent",
            network("  controller: local\n", "    mode: process\n"),
            ControllerOutcome::Refused("controller.local.insecure_process_mode"),
        ),
        (
            "AE2: with the consent it starts and warns",
            network(
                "  controller: local\n",
                "    mode: process\n    insecure_process_mode: true\n",
            ),
            ControllerOutcome::Local {
                network_server: true,
                process_mode: true,
            },
        ),
        (
            "AE3: an external controller enrolls; the server starts none",
            network("  controller: external\n", "    mode: process\n"),
            ControllerOutcome::External,
        ),
    ] {
        assert_eq!(controller_outcome(&contents), expected, "{case}");
    }
}

/// A network configuration without `server.controller`, with `extra`
/// added under `oidc:`.
fn network_without_controller(extra: &str) -> String {
    format!(
        "server:\n  mode: network\n  oidc:\n    issuer: https://issuer.example\n    \
         audience: narsor\n{extra}  tls:\n    termination: proxy\n    trusted_proxies: \
         [10.0.0.0/8]\n"
    )
}

/// A network configuration that starts, with `extra` added under `oidc:`.
fn network_with_oidc(extra: &str) -> String {
    format!(
        "{}  controller: external\n",
        network_without_controller(extra)
    )
}

#[test]
fn client_settings_are_refused_where_they_cannot_work() {
    let cases = [
        (
            "server:\n  mode: trusted\n  oidc:\n    client_id: narsor-cli\n".to_string(),
            "server.oidc.client_id",
        ),
        (
            network_with_oidc("    client_scopes: [openid]\n"),
            "server.oidc.client_scopes",
        ),
        (
            network_with_oidc("    client_id: narsor-cli\n    client_extra_params: [state=x]\n"),
            "server.oidc.client_extra_params",
        ),
        (
            network_with_oidc("    client_id: narsor-cli\n    client_extra_params: [audience]\n"),
            "server.oidc.client_extra_params",
        ),
        (
            network_with_oidc(
                "    client_id: narsor-cli\n    client_redirect_uri: https://example.com/cb\n",
            ),
            "server.oidc.client_redirect_uri",
        ),
        (
            network_with_oidc("    client_id: narsor-cli\n    client_scopes: [\"open id\"]\n"),
            "server.oidc.client_scopes",
        ),
    ];
    for (contents, path) in cases {
        let file = ConfigFile::new(&contents);
        let problems = file.server_problems(&[]);
        assert!(!problems.is_empty(), "accepted:\n{contents}");
        assert_names(&problems, &[path]);
    }
}

/// A configuration file, its environment, and the names the problems must
/// mention (empty: the server starts).
type OwnerRuleCase = (
    String,
    Vec<(&'static str, &'static str)>,
    &'static [&'static str],
);

#[test]
fn the_owner_rule_settings_are_read_and_checked_from_file_and_environment() {
    let with = |owner: &str| format!("{}{owner}", network_with_oidc(""));
    // (file, environment, names in the problems; empty: the server starts)
    let cases: [OwnerRuleCase; 4] = [
        (
            with("  owner_claim: email\n  owner_value: alice@example.com\n"),
            vec![],
            &[],
        ),
        (
            network_with_oidc(""),
            vec![("NARSOR_SERVER__OWNER_VALUE", "alice")],
            &[],
        ),
        (
            with("  owner_subject: alice\n  owner_value: alice\n"),
            vec![],
            &["server.owner_subject", "server.owner_value"],
        ),
        (
            with("  owner_match: sometimes\n"),
            vec![],
            &["server.owner_match", "first_binding, every_request"],
        ),
    ];
    for (contents, env, names) in cases {
        let problems = ConfigFile::new(&contents).server_problems(&env);
        assert_eq!(
            problems.is_empty(),
            names.is_empty(),
            "{contents}{env:?}: {problems:?}"
        );
        assert_names(&problems, names);
    }
}

#[test]
fn a_complete_network_client_config_is_accepted() {
    use std::collections::BTreeMap;

    use narsor_engine::auth::SecurityPlan;
    use narsor_protocol::api::OidcClientConfig;

    let file = ConfigFile::new(&network_with_oidc(
        "    client_id: narsor-cli\n    client_scopes: [openid, offline_access, \
         \"api://narsor/.default\"]\n    client_extra_params: \
         [\"audience=https://narsor.example.com\"]\n    client_redirect_uri: \
         \"http://127.0.0.1:8400/callback\"\n",
    ));
    let env = Environment::new();
    let settings = configure(&file.resolve(Scope::SERVER, &env), &env)
        .unwrap_or_else(|problems| panic!("refused: {problems:?}"));
    let SecurityPlan::Network(plan) = settings.security else {
        panic!("not network mode");
    };
    assert_eq!(
        plan.client,
        Some(OidcClientConfig {
            issuer: "https://issuer.example".to_string(),
            client_id: "narsor-cli".to_string(),
            scopes: vec![
                "openid".to_string(),
                "offline_access".to_string(),
                "api://narsor/.default".to_string(),
            ],
            extra_params: BTreeMap::from([(
                "audience".to_string(),
                "https://narsor.example.com".to_string(),
            )]),
            redirect_uri: Some("http://127.0.0.1:8400/callback".to_string()),
            gateway_login: None,
        })
    );
}

#[test]
fn the_task_egress_filter_is_required_only_when_the_platform_administrator_says_so() {
    let file = ConfigFile::new(&network_with_oidc(""));
    let required = |pairs: &[(&str, &str)]| {
        let env = environment(pairs);
        configure(&file.resolve(Scope::SERVER, &env), &env)
            .unwrap_or_else(|problems| panic!("refused: {problems:?}"))
            .task_egress_required
    };

    assert!(!required(&[]));
    assert!(required(&[(
        "NARSOR_SERVER__TASK_EGRESS__REQUIRED",
        "true"
    )]));
}
