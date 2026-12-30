//! Layering a value out of the flag, the environment, the file and the
//! built-in, per path and for one binary's scope.
//!
//! # Not one call to `set_var`
//!
//! The environment is built as a map and handed to
//! [`resolve_with`](narsor_engine::config::resolve::resolve_with), and the cascade is
//! given both of its directories explicitly. Nothing here reads the process
//! environment, so nothing here can race a test running beside it in the same
//! binary — which is what `std::env::set_var` would guarantee it does.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser as _;
use narsor_catalog_client::ClientOptions;
use narsor_controller::local::LocalArgs;
use narsor_engine::config::cascade::ConfigCascade;
use narsor_engine::config::local_controller;
use narsor_engine::config::resolve::{resolve_with, Environment, Flags, Resolved};
use narsor_engine::config::{Scope, SettingKey, SettingValue, Source};
use narsor_engine::persistence::ServerStatePaths;

/// A temporary directory that deletes itself when it goes out of scope.
struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-resolve-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }

    fn user_dir(&self) -> PathBuf {
        self.path.join("user")
    }

    fn system_dir(&self) -> PathBuf {
        self.path.join("system")
    }

    /// Writes the user's configuration file and returns its path.
    fn user_config(&self, contents: &str) -> PathBuf {
        let path = self.user_dir().join("config.yaml");
        fs::create_dir_all(self.user_dir()).expect("create the user directory");
        fs::write(&path, contents).expect("write the file");
        path
    }

    /// Resolves `scope` against this root's cascade.
    fn resolve(&self, flags: &Flags, env: &[(&str, &str)], scope: Scope) -> Resolved {
        resolve_with(flags, &environment(env), &cascade(self), scope)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// An environment built from pairs, never read from the process.
fn environment(pairs: &[(&str, &str)]) -> Environment {
    pairs
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// A cascade confined to the temporary root.
fn cascade(root: &TempRoot) -> ConfigCascade {
    ConfigCascade::with_dirs(None, Some(root.user_dir()), Some(root.system_dir()))
}

/// No file anywhere.
fn nowhere() -> ConfigCascade {
    ConfigCascade::with_dirs(None, None, None)
}

fn root_flag(root: &str) -> Flags {
    Flags {
        root: Some(PathBuf::from(root)),
        config: None,
    }
}

#[test]
fn the_root_is_layered_flag_then_environment_then_file_then_built_in() {
    let root = TempRoot::new();
    let built_in = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(built_in.root(), Path::new("./.narsor"));
    assert_eq!(built_in.source(SettingKey::GlobalRoot), &Source::BuiltIn);

    let path = root.user_config("global:\n  root: /from/the/file\n");
    let file = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(file.root(), Path::new("/from/the/file"));
    assert_eq!(file.source(SettingKey::GlobalRoot), &Source::File(path));

    let env = [("NARSOR_GLOBAL__ROOT", "/from/the/environment")];
    let from_env = root.resolve(&Flags::default(), &env, Scope::SERVER);
    assert_eq!(from_env.root(), Path::new("/from/the/environment"));
    assert_eq!(
        from_env.source(SettingKey::GlobalRoot),
        &Source::Env("NARSOR_GLOBAL__ROOT".to_string()),
        "the source names the variable, not the word 'environment'"
    );

    let flag = root.resolve(&root_flag("/from/the/flag"), &env, Scope::SERVER);
    assert_eq!(flag.root(), Path::new("/from/the/flag"));
    assert_eq!(flag.source(SettingKey::GlobalRoot), &Source::Flag("--root"));
}

#[test]
fn an_environment_variable_named_after_the_path_beats_the_file() {
    let root = TempRoot::new();
    root.user_config("server:\n  bind: 127.0.0.1:7000\n");

    let resolved = root.resolve(
        &Flags::default(),
        &[("NARSOR_SERVER__BIND", "127.0.0.1:8000")],
        Scope::SERVER,
    );

    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(
        resolved.text(SettingKey::ServerBind),
        Some("127.0.0.1:8000")
    );
    assert_eq!(
        resolved.source(SettingKey::ServerBind),
        &Source::Env("NARSOR_SERVER__BIND".to_string())
    );
}

#[test]
fn server_directories_are_relative_to_the_root_unless_absolute() {
    // AE5, for the server and for every client that reads server.state.
    let root = TempRoot::new();
    for (state, expected) in [
        (Some("/var/lib/narsor-state"), "/var/lib/narsor-state"),
        (None, "/srv/narsor/state"),
        (Some("."), "/srv/narsor"),
    ] {
        let state_line = state.map_or(String::new(), |state| format!("  state: {state}\n"));
        root.user_config(&format!(
            "global:\n  root: /srv/narsor\nserver:\n  mode: trusted\n{state_line}"
        ));
        for scope in [Scope::SERVER, Scope::WEB, Scope::TUI, Scope::CLI] {
            let resolved = root.resolve(&Flags::default(), &[], scope);
            assert!(resolved.is_ok(), "{scope:?}: {:?}", resolved.errors());
            assert_eq!(
                resolved.state_dir(),
                Path::new(expected),
                "{scope:?} {state:?}"
            );
        }
    }
}

#[test]
fn the_catalogue_folder_of_the_clients_is_their_own_setting() {
    let root = TempRoot::new();
    for (file, expected, is_set) in [
        ("", "/srv/narsor/catalog", false),
        // The removed setting is named in a warning, and never read.
        ("server:\n  catalog: old\n", "/srv/narsor/catalog", false),
        (
            "server:\n  catalog: old\nclient:\n  catalog: mine\n",
            "/srv/narsor/mine",
            true,
        ),
        (
            "client:\n  catalog: /home/ann/catalogue\n",
            "/home/ann/catalogue",
            true,
        ),
    ] {
        root.user_config(&format!("global:\n  root: /srv/narsor\n{file}"));
        for scope in [Scope::WEB, Scope::TUI, Scope::CLI] {
            let resolved = root.resolve(&Flags::default(), &[], scope);
            assert!(resolved.is_ok(), "{scope:?}: {:?}", resolved.errors());
            assert_eq!(
                resolved.client_catalog(),
                Path::new(expected),
                "{scope:?} {file}"
            );
            let from_file = matches!(resolved.source(SettingKey::ClientCatalog), Source::File(_));
            assert_eq!(from_file, is_set, "{scope:?} {file}");
        }
    }

    root.user_config("server:\n  catalog: old\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    let warning = narsor_engine::config::legacy::warning(&resolved, &Default::default())
        .expect("a warning about the removed setting");
    assert!(
        warning.contains("server.catalog") && warning.contains("client.catalog"),
        "{warning}"
    );
}

/// `narsor-controller local` as the server starts it, for parsing the
/// arguments the server hands it.
#[derive(Debug, clap::Parser)]
struct ControllerArgs {
    #[command(flatten)]
    local: LocalArgs,
}

#[test]
fn every_binary_keeps_its_own_directory_below_the_state_and_work_roots() {
    // KTD6, KTD7: the roots are configured; each binary appends its name.
    let root = TempRoot::new();
    for (state, expected_state, expected_work) in [
        (None, "/srv/narsor/state", "/srv/narsor/work"),
        (
            Some("/var/lib/narsor"),
            "/var/lib/narsor",
            "/srv/narsor/work",
        ),
    ] {
        let state_line = state.map_or(String::new(), |state| format!("  state: {state}\n"));
        root.user_config(&format!(
            "global:\n  root: /srv/narsor\nserver:\n{state_line}"
        ));
        let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
        assert!(resolved.is_ok(), "{:?}", resolved.errors());

        let server = ServerStatePaths::new(resolved.state_dir());
        assert_eq!(
            server.dir(),
            Path::new(expected_state).join("narsor-server"),
            "{state:?}"
        );

        // What the server hands its local controller, as the controller
        // reads it.
        let args = std::iter::once(OsString::from("narsor-controller")).chain(
            local_controller::root_args(resolved.state_dir(), Some(resolved.work_dir())),
        );
        let controller = ControllerArgs::try_parse_from(args)
            .expect("the controller accepts the roots")
            .local
            .directories()
            .expect("the roots are enough");
        assert_eq!(controller.state_root, Path::new(expected_state));
        assert_eq!(
            controller.state.dir(),
            Path::new(expected_state).join("narsor-controller-local"),
            "{state:?}"
        );
        assert_eq!(
            controller.work.dir(),
            Path::new(expected_work).join("narsor-controller-local"),
            "{state:?}"
        );
    }
}

#[test]
fn a_hand_started_controller_refuses_the_flags_the_roots_replaced() {
    for (args, replacement) in [
        (&["--storage", "/x", "--work-root", "/w"][..], "--work-root"),
        (
            &["--credential-file", "/c", "--work-root", "/w"][..],
            "--state-root",
        ),
    ] {
        let parsed = ControllerArgs::try_parse_from(
            std::iter::once("narsor-controller").chain(args.iter().copied()),
        )
        .expect("still parsed, to explain the refusal");
        let refused = parsed.local.directories().expect_err("refused");
        assert!(refused.message.contains(replacement), "{}", refused.message);
        assert_eq!(refused.code, 2, "a usage error");
    }
}

#[test]
fn the_root_flag_alone_moves_every_server_directory() {
    let resolved = resolve_with(
        &root_flag("/x"),
        &environment(&[]),
        &nowhere(),
        Scope::SERVER,
    );

    assert_eq!(resolved.state_dir(), Path::new("/x/state"));
    assert_eq!(resolved.work_dir(), Path::new("/x/work"));
    assert_eq!(
        resolved.source(SettingKey::StateDir),
        &Source::BuiltIn,
        "a directory keeps the source of its own key"
    );
}

#[test]
fn with_nothing_anywhere_every_scoped_setting_is_built_in_and_nothing_fails() {
    // AE2: no file, no home, no XDG — and a working command.
    let resolved = resolve_with(&Flags::default(), &environment(&[]), &nowhere(), Scope::ALL);

    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    for setting in SettingKey::ALL {
        assert_eq!(resolved.source(setting), &Source::BuiltIn, "{setting}");
    }
    assert_eq!(
        resolved.client_catalog().to_string_lossy(),
        "./.narsor/catalog"
    );
    assert_eq!(resolved.state_dir().to_string_lossy(), "./.narsor/state");
    assert_eq!(resolved.agent_harness(), "claude-code");
    assert_eq!(
        resolved.log_directive(),
        None,
        "no level, no subscriber (D-N)"
    );
}

#[test]
fn old_flat_variables_and_other_sections_variables_are_not_read() {
    let root = TempRoot::new();
    let resolved = root.resolve(
        &Flags::default(),
        &[
            ("NARSOR_SERVER_MODE", "network"),
            ("NARSOR_WEB__BIND", "bad"),
        ],
        Scope::SERVER,
    );

    assert!(
        resolved.is_ok(),
        "an unscoped variable is not checked: {:?}",
        resolved.errors()
    );
    assert_eq!(resolved.text(SettingKey::ServerMode), Some("trusted"));
}

#[test]
fn an_empty_environment_variable_counts_as_unset() {
    // D-J: that is how Kubernetes renders an unset key of a ConfigMap.
    let root = TempRoot::new();
    let path = root.user_config("server:\n  state: /from/the/file\n");

    let resolved = root.resolve(
        &Flags::default(),
        &[("NARSOR_SERVER__STATE", "")],
        Scope::SERVER,
    );

    assert_eq!(resolved.state_dir(), Path::new("/from/the/file"));
    assert_eq!(resolved.source(SettingKey::StateDir), &Source::File(path));
}

#[test]
fn rust_log_wins_over_the_level_and_is_the_source_reported() {
    // D-K: RUST_LOG takes per-target directives, so the sharper instrument
    // wins — and `config show` names the variable that actually took effect.
    let level = environment(&[("NARSOR_GLOBAL__LOG_LEVEL", "warn")]);
    let resolved = resolve_with(&Flags::default(), &level, &nowhere(), Scope::CLI);
    assert_eq!(resolved.log_directive(), Some("warn".to_string()));

    let both = environment(&[
        ("RUST_LOG", "narsor_engine::engine=debug"),
        ("NARSOR_GLOBAL__LOG_LEVEL", "warn"),
    ]);
    let resolved = resolve_with(&Flags::default(), &both, &nowhere(), Scope::CLI);
    assert_eq!(
        resolved.value(SettingKey::LogLevel),
        &SettingValue::Text("narsor_engine::engine=debug".to_string())
    );
    assert_eq!(
        resolved.source(SettingKey::LogLevel),
        &Source::Env("RUST_LOG".to_string())
    );
}

#[test]
fn a_broken_file_yields_errors_and_still_yields_every_value() {
    // D-D: resolution never returns a Result, because the decision to refuse
    // to start belongs to the caller — `config show` makes the other one.
    let root = TempRoot::new();
    let path = root.user_config("global:\n  nonsense: 1\n  log_level: shouting\n");

    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);

    assert!(!resolved.is_ok());
    assert_eq!(resolved.errors().len(), 2);
    assert!(!resolved.has_usage_error(), "this one is exit code 1");
    for error in resolved.errors() {
        assert!(error.to_string().contains(&path.display().to_string()));
    }
    assert_eq!(resolved.state_dir().to_string_lossy(), "./.narsor/state");
    assert_eq!(resolved.source(SettingKey::StateDir), &Source::BuiltIn);
}

#[test]
fn a_named_file_that_is_not_there_is_flagged_as_a_usage_error() {
    let root = TempRoot::new();
    let missing = root.path.join("nope.yaml");
    let cascade = ConfigCascade::with_dirs(
        Some(missing.clone()),
        Some(root.user_dir()),
        Some(root.system_dir()),
    );

    let resolved = resolve_with(&Flags::default(), &environment(&[]), &cascade, Scope::CLI);

    assert!(!resolved.is_ok());
    assert!(
        resolved.has_usage_error(),
        "the operator named a file that is not there: exit code 2"
    );
    assert!(resolved.errors()[0].to_string().contains("nope.yaml"));
}

#[test]
fn a_setting_given_in_the_environment_is_held_to_the_same_contract_as_the_file() {
    // R6 asks for the two to be interchangeable; they only are if a nonsense
    // value is refused in both.
    let env = environment(&[("NARSOR_TUI__REFRESH_INTERVAL", "tomorrow")]);

    let resolved = resolve_with(&Flags::default(), &env, &nowhere(), Scope::TUI);

    assert!(!resolved.is_ok());
    let message = resolved.errors()[0].to_string();
    assert!(
        message.contains("NARSOR_TUI__REFRESH_INTERVAL"),
        "{message}"
    );
    assert!(message.contains("tomorrow"), "{message}");
    assert_eq!(resolved.errors()[0].key(), Some("tui.refresh_interval"));
}

#[test]
fn resolving_writes_nothing_and_needs_no_writable_home() {
    // R9.
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::ALL);

    assert!(resolved.is_ok());
    assert!(
        !root.user_dir().exists(),
        "nothing was created to resolve a setting"
    );
}

#[test]
fn the_default_profile_comes_from_the_server_defaults_group_and_the_removed_backend_is_skipped() {
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(resolved.default_profile(), "default");

    root.user_config("server:\n  defaults:\n    backend: k8s-prod\n    profile: \"a b\"\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    // The removed `server.defaults.backend` is no error: it is ignored.
    let keys: Vec<_> = resolved.errors().iter().filter_map(|e| e.key()).collect();
    assert_eq!(keys, vec!["server.defaults.profile"]);
    assert_eq!(
        resolved.default_profile(),
        "default",
        "a refused value never takes effect"
    );
}

#[test]
fn local_tasks_keep_the_hosts_home_unless_the_controller_section_says_otherwise() {
    use narsor_engine::runner::{HarnessHome, HomeMode};
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::CONTROLLER);
    assert_eq!(
        resolved.local_harness_home(),
        HarnessHome {
            mode: HomeMode::Host,
            ..HarnessHome::default()
        }
    );

    root.user_config(
        "controller:\n  local:\n    home: private\n    codex_home: /home/me/.codex\n    claude_config_dir: /home/me/.claude\n    claude_profile_source: /srv/claude-profile\n",
    );
    let resolved = root.resolve(&Flags::default(), &[], Scope::CONTROLLER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(
        resolved.local_harness_home(),
        HarnessHome {
            mode: HomeMode::Private,
            codex_home: Some(PathBuf::from("/home/me/.codex")),
            claude_config_dir: Some(PathBuf::from("/home/me/.claude")),
            claude_profile_source: Some(PathBuf::from("/srv/claude-profile")),
        }
    );

    let resolved = root.resolve(
        &Flags::default(),
        &[("NARSOR_CONTROLLER__LOCAL__CODEX_HOME", ".codex")],
        Scope::CONTROLLER,
    );
    assert!(
        resolved.errors()[0].to_string().contains("absolute"),
        "{}",
        resolved.errors()[0]
    );
}

#[test]
fn local_tasks_run_as_host_processes_unless_the_controller_section_says_docker() {
    use narsor_engine::config::local_controller::LocalMode;
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::CONTROLLER);
    assert_eq!(resolved.local_mode(), LocalMode::Process);

    // The removed update interval is ignored, not refused: the startup
    // warning names its replacement.
    root.user_config(
        "controller:\n  local:\n    mode: docker\n    docker:\n      update_interval: 6h\n",
    );
    let environment = [("NARSOR_CONTROLLER__LOCAL__DOCKER__UPDATE_INTERVAL", "none")];
    let resolved = root.resolve(&Flags::default(), &environment, Scope::CONTROLLER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(resolved.local_mode(), LocalMode::Docker);
    assert!(matches!(
        resolved.source(SettingKey::LocalMode),
        Source::File(_)
    ));
    let warning = narsor_engine::config::legacy::warning(
        &resolved,
        &environment
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    )
    .expect("a warning");
    assert!(
        warning.contains("controller.local.docker.update_interval")
            && warning.contains("client.image.check_interval"),
        "{warning}"
    );

    root.user_config("controller:\n  local:\n    mode: dokcer\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::CONTROLLER);
    let error = resolved.errors()[0].to_string();
    assert!(
        error.contains("controller.local.mode") && error.contains("process, docker"),
        "{error}"
    );
}

/// Like every removed key of the tree: an old file still loads, and the key
/// is no setting any more. A key that never existed is refused.
#[test]
fn the_removed_repository_address_mode_is_ignored_and_no_setting_any_more() {
    let root = TempRoot::new();
    let key = "controller.local.remote_repositories";
    assert_eq!(SettingKey::from_key(key), None);

    root.user_config("controller:\n  local:\n    mode: docker\n    remote_repositories: trust\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::CONTROLLER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());

    root.user_config("controller:\n  local:\n    remote_repository: trust\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::CONTROLLER);
    let keys: Vec<_> = resolved.errors().iter().filter_map(|e| e.key()).collect();
    assert_eq!(keys, vec!["controller.local.remote_repository"]);
}

#[test]
fn the_observer_worker_is_off_unless_the_observer_group_enables_it() {
    use narsor_engine::config::ObserverWorkerConfig;
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(resolved.observer_worker(), None);

    root.user_config(
        "server:\n  observer:\n    enabled: true\n    server_url: https://narsor.example.com/\n    secrets_dir: /etc/narsor/observer-secrets\n    script_user: narsor-observer-script\n",
    );
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(
        resolved.observer_worker(),
        Some(ObserverWorkerConfig {
            server: Some("https://narsor.example.com".to_string()),
            placement: None,
            script_user: Some("narsor-observer-script".to_string()),
            insecure_same_user: false,
        })
    );
    assert_eq!(
        resolved.secrets_dir(),
        Some(PathBuf::from("/etc/narsor/observer-secrets"))
    );

    root.user_config(
        "server:\n  observer:\n    enabled: true\n    placement: task_image\n    insecure_same_user: true\n",
    );
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(
        resolved.observer_worker().unwrap().placement.as_deref(),
        Some("task_image")
    );

    // The switches as the variables' text.
    let resolved = TempRoot::new().resolve(
        &Flags::default(),
        &[
            ("NARSOR_SERVER__OBSERVER__ENABLED", "true"),
            ("NARSOR_SERVER__OBSERVER__INSECURE_SAME_USER", "true"),
        ],
        Scope::SERVER,
    );
    assert!(resolved.observer_worker().unwrap().insecure_same_user);

    root.user_config(
        "server:\n  observer:\n    enabled: on\n    secrets_dir: relative/dir\n    placement: host\n",
    );
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(resolved.errors().len(), 3, "{:?}", resolved.errors());
}

#[test]
fn agent_args_come_from_the_runner_section_or_its_variable_and_are_checked() {
    let root = TempRoot::new();
    root.user_config(
        "runner:\n  agent_args:\n    claude: [--dangerously-skip-permissions, --max-turns, 5, \"--append-system-prompt=a b\", \"--search=a,b\"]\n    codex: [--x]\n",
    );
    let resolved = root.resolve(&Flags::default(), &[], Scope::RUNNER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    let args = resolved.agent_args();
    assert_eq!(
        args["claude"],
        [
            "--dangerously-skip-permissions",
            "--max-turns",
            "5",
            "--append-system-prompt=a b",
            "--search=a,b"
        ]
    );
    assert_eq!(args["codex"], ["--x"]);

    let env = [("NARSOR_RUNNER__AGENT_ARGS", "{claude-code: [--a, \"b c\"]}")];
    let resolved = root.resolve(&Flags::default(), &env, Scope::RUNNER);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(resolved.agent_args()["claude"], ["--a", "b c"]);

    for bad in ["[--a]", "{nobody: [--a]}", "{claude: --a}"] {
        let resolved = root.resolve(
            &Flags::default(),
            &[("NARSOR_RUNNER__AGENT_ARGS", bad)],
            Scope::RUNNER,
        );
        assert!(!resolved.is_ok(), "{bad}");
    }

    root.user_config("runner:\n  agent_args: [--a]\n");
    assert!(!root.resolve(&Flags::default(), &[], Scope::RUNNER).is_ok());
}

#[test]
fn the_task_limit_defaults_to_one_and_refuses_zero() {
    let root = TempRoot::new();
    assert_eq!(
        root.resolve(&Flags::default(), &[], Scope::SERVER)
            .max_concurrent_tasks(),
        Some(1)
    );

    root.user_config("server:\n  max_concurrent_tasks: 10\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(resolved.max_concurrent_tasks(), Some(10));

    root.user_config("server:\n  max_concurrent_tasks: 0\n");
    assert!(!root.resolve(&Flags::default(), &[], Scope::SERVER).is_ok());
}

#[test]
fn the_tui_refresh_interval_defaults_to_ten_seconds_and_the_environment_beats_the_file() {
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::TUI);
    assert_eq!(resolved.tui_refresh_interval(), Some(10));

    root.user_config("tui:\n  refresh_interval: 30s\n");
    let resolved = root.resolve(&Flags::default(), &[], Scope::CLI);
    assert_eq!(
        resolved.tui_refresh_interval(),
        Some(30),
        "narsor-cli reads the tui section too (R25)"
    );

    let resolved = root.resolve(
        &Flags::default(),
        &[("NARSOR_TUI__REFRESH_INTERVAL", "none")],
        Scope::TUI,
    );
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    assert_eq!(resolved.tui_refresh_interval(), None, "none turns it off");
}

/// A setting that is not in the scope of the program panics when it is read.
#[test]
fn the_settings_of_the_tui_are_enough_for_its_catalogue_client() {
    let root = TempRoot::new();
    let resolved = root.resolve(&Flags::default(), &[], Scope::TUI);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    for server in [None, Some("https://narsor.example.com")] {
        let api = narsor::api::ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        let options = ClientOptions::of(&resolved, server, Arc::new(api));
        assert_eq!(options.local_secrets.is_some(), server.is_none());
    }
    assert_eq!(resolved.image_check_interval(), Some(24 * 3600));
}

#[test]
fn the_clients_server_is_normalized_layered_and_refused_when_not_https() {
    let root = TempRoot::new();
    let path = root.user_config("client:\n  server: https://a.example.com/\n");

    let from_file = root.resolve(&Flags::default(), &[], Scope::CLI);
    assert!(from_file.is_ok(), "{:?}", from_file.errors());
    assert_eq!(
        from_file.text(SettingKey::ClientServer),
        Some("https://a.example.com")
    );
    assert_eq!(
        from_file.source(SettingKey::ClientServer),
        &Source::File(path.clone())
    );

    let from_env = root.resolve(
        &Flags::default(),
        &[("NARSOR_CLIENT__SERVER", "https://b.example.com")],
        Scope::TUI,
    );
    assert_eq!(
        from_env.text(SettingKey::ClientServer),
        Some("https://b.example.com")
    );

    root.user_config("client:\n  server: http://a.example.com\n");
    let refused = root.resolve(&Flags::default(), &[], Scope::WEB);
    assert!(!refused.is_ok());
    let message = refused.errors()[0].to_string();
    assert!(message.contains("client.server"), "{message}");
    assert!(message.contains(&path.display().to_string()), "{message}");

    // The server does not read the clients' section, so it is not stopped.
    assert!(root.resolve(&Flags::default(), &[], Scope::SERVER).is_ok());
}

#[test]
fn the_server_logs_warnings_by_default_and_other_binaries_stay_silent() {
    // The server's log holds the history of failed automation runs; a
    // client writing to stderr would draw over the terminal interface.
    let resolved = resolve_with(
        &Flags::default(),
        &environment(&[]),
        &nowhere(),
        Scope::SERVER,
    );
    assert_eq!(resolved.log_directive(), Some("warn".to_string()));
    assert_eq!(resolved.source(SettingKey::LogLevel), &Source::BuiltIn);

    for scope in [Scope::CLI, Scope::TUI, Scope::WEB, Scope::ALL] {
        let resolved = resolve_with(&Flags::default(), &environment(&[]), &nowhere(), scope);
        assert_eq!(resolved.log_directive(), None, "{scope:?}");
    }
}

#[test]
fn log_level_off_or_rust_log_still_decides_for_the_server() {
    let root = TempRoot::new();
    root.user_config("global:\n  log_level: off\n");
    let off = root.resolve(&Flags::default(), &[], Scope::SERVER);
    assert_eq!(off.log_directive(), None);

    let rust_log = root.resolve(
        &Flags::default(),
        &[("RUST_LOG", "narsor=debug")],
        Scope::SERVER,
    );
    assert_eq!(rust_log.log_directive(), Some("narsor=debug".to_string()));
}
