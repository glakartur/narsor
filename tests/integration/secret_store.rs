//! `narsor-controller local secret set`: the controller stores a secret
//! where the server and the controller it starts read it, apart for the
//! tasks and for the automations. `narsor-cli secret set` goes through the
//! server instead (`cli_secret`); this command stays for a computer without
//! a running server.

use std::ffi::OsString;
use std::fs;
use std::iter;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use clap::Parser as _;
use narsor::cli::Cli;
use narsor_controller::controller::ControllerError;
use narsor_controller::local::container::secrets::SecretStore;
use narsor_controller::local::paths::ControllerStatePaths;
use narsor_controller::local::{run_local_helper, LocalCommand};
use narsor_engine::config::cascade::ConfigCascade;
use narsor_engine::config::resolve::{resolve_with, Environment, Flags, Resolved};
use narsor_engine::config::Scope;
use narsor_observer_worker::worker::check_secrets_dir;
use narsor_protocol::controller::RuntimeKind;
use narsor_server::runtime::prepare_automation_secrets;
use narsor_shared::config::local_controller;

/// A temporary directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "narsor-secret-store-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create the directory");
        Self(dir)
    }

    /// A configuration file that puts the daemon's state under this
    /// directory; `more` holds further lines of its `server` section.
    fn config_file(&self, more: &str) -> PathBuf {
        let path = self.0.join("config.yaml");
        let state = self.0.join("state");
        fs::write(
            &path,
            format!("server:\n  state: {}\n{more}", state.display()),
        )
        .expect("write the configuration");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `narsor-controller`'s `local` helper commands, as the binary parses
/// them.
#[derive(Debug, clap::Parser)]
struct Controller {
    #[command(subcommand)]
    backend: Backend,
}

#[derive(Debug, clap::Subcommand)]
enum Backend {
    Local {
        #[command(subcommand)]
        command: LocalCommand,
    },
}

/// The configuration file `config` as `scope` resolves it.
fn resolved(config: &Path, scope: Scope) -> Resolved {
    let cascade = ConfigCascade::with_dirs(Some(config.to_path_buf()), None, None);
    let resolved = resolve_with(&Flags::default(), &Environment::new(), &cascade, scope);
    assert!(resolved.is_ok(), "{:?}", resolved.errors());
    resolved
}

/// `narsor-controller local secret set gitlab-token --runtime <runtime>`
/// with `value` on stdin, for the daemon of the configuration `config`.
fn set(config: &Path, runtime: RuntimeKind, value: &str) -> Result<(), ControllerError> {
    let config = resolved(config, Scope::CLI);
    let mut args: Vec<OsString> = ["local", "secret", "set"].map(OsString::from).into();
    args.extend(local_controller::root_args(config.state_dir(), None));
    args.extend(["--runtime".into(), runtime.as_str().into()]);
    if let (RuntimeKind::Automation, Some(dir)) = (runtime, config.secrets_dir()) {
        args.extend(["--automation-secrets-dir".into(), dir.into()]);
    }
    args.extend(["--".into(), "gitlab-token".into()]);
    let parsed =
        Controller::try_parse_from(iter::once(OsString::from("narsor-controller")).chain(args))
            .expect("the controller accepts the arguments");
    let Backend::Local { command } = parsed.backend;
    run_local_helper(command, &mut value.as_bytes())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Covers AE1: each value lands where the server of the same configuration
/// has it read: the tasks' in the store of its controller, the automations'
/// in the directory for their worker.
#[test]
fn one_name_keeps_a_value_for_the_tasks_and_another_for_the_automations() {
    let temp = TempDir::new();
    let config = temp.config_file("");

    set(&config, RuntimeKind::Runner, "glpat-runner\n").expect("stored");
    set(&config, RuntimeKind::Automation, "glpat-automation\n").expect("stored");

    let server = resolved(&config, Scope::SERVER);
    let tasks = SecretStore::of(&ControllerStatePaths::new(server.state_dir()));
    assert_eq!(
        tasks.read("gitlab-token").unwrap().as_deref(),
        Some("glpat-runner")
    );
    let automations = prepare_automation_secrets(&server).expect("the server starts");
    let file = automations.dir().join("gitlab-token");
    assert_eq!(fs::read_to_string(&file).unwrap(), "glpat-automation");
    assert_eq!((mode(&file), mode(automations.dir())), (0o600, 0o700));
}

/// The worker of the process mode refuses to start without its directory, so
/// the server makes the default one, also when nobody stored a value yet.
#[test]
fn a_server_without_the_setting_gives_its_worker_a_private_empty_directory() {
    let temp = TempDir::new();
    let server = resolved(&temp.config_file(""), Scope::SERVER);

    let secrets = prepare_automation_secrets(&server).expect("the server starts");

    assert!(secrets.dir().starts_with(server.state_dir()));
    assert_eq!(check_secrets_dir(secrets.dir()), Ok(()));
    assert_eq!(fs::read_dir(secrets.dir()).unwrap().count(), 0);

    // Never through a link: it could lead to files others can read.
    let elsewhere = temp.0.join("elsewhere");
    fs::rename(secrets.dir(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, secrets.dir()).unwrap();
    let refused = prepare_automation_secrets(&server).unwrap_err();
    assert!(refused.message.contains("symbolic link"), "{refused:?}");
    let refused = set(&temp.config_file(""), RuntimeKind::Automation, "value").unwrap_err();
    assert!(refused.message.contains("symbolic link"), "{refused:?}");
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// `server.observer.secrets_dir` is the owner's directory: the server does
/// not create it, and the command creates a missing one but changes nothing
/// of one that is there.
#[test]
fn a_configured_directory_gets_the_value_and_keeps_its_mode() {
    let temp = TempDir::new();
    let dir = temp.0.join("observer-secrets");
    let config = temp.config_file(&format!(
        "  observer:\n    secrets_dir: {}\n",
        dir.display()
    ));

    let server = prepare_automation_secrets(&resolved(&config, Scope::SERVER)).unwrap();
    assert_eq!(server.dir(), dir);
    assert!(!dir.exists(), "a missing one stays the worker's error");

    set(&config, RuntimeKind::Automation, "first").expect("stored");
    assert_eq!(mode(&dir), 0o700);

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
    set(&config, RuntimeKind::Automation, "second").expect("stored");
    assert_eq!(mode(&dir), 0o750);
    let file = dir.join("gitlab-token");
    assert_eq!(fs::read_to_string(&file).unwrap(), "second");
    assert_eq!(mode(&file), 0o600);
}

/// `/usr` is root's, so for any other user it is a directory of another user.
#[test]
fn a_directory_of_another_user_is_refused_by_its_name() {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root owns the directory of the test");
        return;
    }
    let temp = TempDir::new();
    let config = temp.config_file("  observer:\n    secrets_dir: /usr\n");

    let refused = set(&config, RuntimeKind::Automation, "glpat-secret").unwrap_err();

    assert!(
        refused.message.contains("no permission") && refused.message.contains("/usr"),
        "{refused:?}"
    );
    assert!(!refused.message.contains("glpat-secret"), "{refused:?}");
}

#[test]
fn secret_set_without_a_runtime_is_a_usage_error_that_names_both() {
    let error = Cli::try_parse_from(["narsor-cli", "secret", "set", "gitlab-token"])
        .expect_err("no runtime");

    assert_eq!(error.exit_code(), 2);
    let message = error.to_string();
    assert!(message.contains("--runtime"), "{message}");
    assert!(message.contains("runner|automation"), "{message}");
}
