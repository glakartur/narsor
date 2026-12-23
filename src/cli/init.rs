use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use clap::{Args, ValueEnum};
use narsor_shared::catalog_paths::OLD_RUNTIME_FILES;
use serde_yaml::{Mapping, Value};

use crate::{
    cli::{
        commands::{controller_program, CliError, Result},
        prompt,
    },
    config::{
        self,
        local_controller::{self as local, ContainerEngine, PROCESS_MODE_RISK},
        ConfigCascade, Scope, Section, SettingKey, SettingValue,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InitRole {
    Local,
    Frontend,
    Server,
}

/// How the local controller runs tasks (`controller.local.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LocalWorkMode {
    /// On the host, as the user.
    Process,
    /// In a hardened container on the local Docker daemon.
    Docker,
}

/// The container engine of the docker work mode
/// (`controller.local.engine`), as `--docker-engine` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DockerEngineArg {
    Docker,
    Podman,
}

impl From<DockerEngineArg> for ContainerEngine {
    fn from(engine: DockerEngineArg) -> Self {
        match engine {
            DockerEngineArg::Docker => ContainerEngine::Docker,
            DockerEngineArg::Podman => ContainerEngine::Podman,
        }
    }
}

/// Asks whether an engine can run the docker work mode: its version, or
/// why not.
type DockerCheck<'a> = &'a dyn Fn(ContainerEngine) -> std::result::Result<String, String>;

/// The secret the example task image gives Claude Code its token from.
const CLAUDE_TOKEN_SECRET: &str = "claude-token";

/// The example catalogue's runtime files (docs/user/local-docker.md), by
/// their name in the runtime directory.
const EXAMPLE_RUNTIMES: [(&str, &str); 2] = [
    (
        RUNNER_FILE,
        include_str!("../../examples/catalog/runtime/runtime-runner.yaml"),
    ),
    (
        "runtime-automation.yaml",
        include_str!("../../examples/catalog/runtime/runtime-automation.yaml"),
    ),
];

/// The file of the runtime of tasks.
const RUNNER_FILE: &str = "runtime-runner.yaml";

/// The files of the example's components, by their path in the runtime
/// directory.
const EXAMPLE_COMPONENTS: &[(&str, &str)] = &[
    (
        "components/base-tools/component.yaml",
        include_str!("../../examples/catalog/runtime/components/base-tools/component.yaml"),
    ),
    (
        "components/base-tools/install.sh",
        include_str!("../../examples/catalog/runtime/components/base-tools/install.sh"),
    ),
    (
        "components/claude-code/component.yaml",
        include_str!("../../examples/catalog/runtime/components/claude-code/component.yaml"),
    ),
    (
        "components/claude-code/install.sh",
        include_str!("../../examples/catalog/runtime/components/claude-code/install.sh"),
    ),
    (
        "components/claude-code/version.sh",
        include_str!("../../examples/catalog/runtime/components/claude-code/version.sh"),
    ),
    (
        "components/glab/component.yaml",
        include_str!("../../examples/catalog/runtime/components/glab/component.yaml"),
    ),
    (
        "components/glab/install.sh",
        include_str!("../../examples/catalog/runtime/components/glab/install.sh"),
    ),
    (
        "components/glab/version.sh",
        include_str!("../../examples/catalog/runtime/components/glab/version.sh"),
    ),
];

/// The component `init` writes but does not list: it needs a token a new
/// installation does not have, and a task refuses to start without it.
const EXAMPLE_OPTIONAL_COMPONENT: &str = "  - glab\n";

fn role_name(role: InitRole) -> &'static str {
    match role {
        InitRole::Local => "local",
        InitRole::Frontend => "frontend",
        InitRole::Server => "server",
    }
}

#[derive(Debug, Default, Args)]
pub struct InitOptions {
    /// What this installation will do.
    #[arg(long, value_enum)]
    role: Option<InitRole>,

    /// Do not prompt; all role-specific settings must be provided explicitly.
    #[arg(long)]
    non_interactive: bool,

    /// Root directory for Narsor data (default ~/.narsor); `catalog`, `state` and `work` are created under it.
    #[arg(long, value_name = "DIRECTORY")]
    data_dir: Option<PathBuf>,

    /// Configuration file to create or update instead of the effective Narsor configuration.
    #[arg(long, value_name = "FILE")]
    config_file: Option<PathBuf>,

    /// Address on which a network-mode server listens.
    #[arg(long, value_name = "HOST:PORT")]
    server_bind: Option<String>,

    /// HTTPS OIDC issuer for server mode.
    #[arg(long, value_name = "HTTPS_URL")]
    oidc_issuer: Option<String>,

    /// OIDC audience for server mode.
    #[arg(long, value_name = "AUDIENCE")]
    oidc_audience: Option<String>,

    /// Trusted TLS-terminating proxy address or CIDR (may be repeated).
    #[arg(long = "trusted-proxy", value_name = "IP_OR_CIDR")]
    trusted_proxies: Vec<String>,

    /// How local tasks run (local role): process (on the host as your user)
    /// or docker (in a hardened container; needs rootful Docker or Podman).
    /// The server role runs docker; its process mode needs
    /// --insecure-process-mode.
    #[arg(long, value_enum, value_name = "MODE")]
    local_mode: Option<LocalWorkMode>,

    /// The container engine of the docker work mode. Without it, init
    /// checks both and takes the one that is ready, Docker when both are.
    #[arg(long, value_enum, value_name = "ENGINE")]
    docker_engine: Option<DockerEngineArg>,

    /// Server role: run tasks as processes on the host instead of in Docker.
    /// A task then runs as the server's account and can read the server's
    /// state, other tasks and the automation secrets. Writes the consent
    /// controller.local.insecure_process_mode: true.
    #[arg(long)]
    insecure_process_mode: bool,
}

#[derive(Debug, Default, Args)]
pub struct PurgeOptions {
    /// Do not ask for confirmation.
    #[arg(long)]
    yes: bool,

    /// Narsor data directory to remove (defaults to ~/.narsor).
    #[arg(long, value_name = "DIRECTORY")]
    data_dir: Option<PathBuf>,

    /// Configuration file to remove instead of the effective Narsor configuration.
    #[arg(long, value_name = "FILE")]
    config_file: Option<PathBuf>,
}

pub fn run(options: InitOptions, global_config: Option<&Path>) -> Result<()> {
    run_with(options, global_config, &controller_docker_check)
}

fn run_with(
    options: InitOptions,
    global_config: Option<&Path>,
    docker_check: DockerCheck<'_>,
) -> Result<()> {
    let role = select_role(options.role, options.non_interactive)?;
    let config_path = select_config_path(
        options.config_file.clone(),
        global_config,
        options.non_interactive,
    )?;
    let keep_existing = path_exists(&config_path)?;
    let target = if keep_existing {
        let mut name = config_path.as_os_str().to_owned();
        name.push(".new");
        PathBuf::from(name)
    } else {
        config_path.clone()
    };
    let data_dir = select_data_directory(
        options.data_dir.clone(),
        options.non_interactive || keep_existing,
    )?;
    // What an existing file sets stays the default of an update: its work
    // mode and the catalogue it names. Values that do not hold up are
    // skipped here; the file itself is left unchanged.
    let existing = keep_existing.then(|| config::file::load(&config_path, &Scope::ALL).values);
    let (local_mode, engine) = select_local_mode(
        role,
        options.local_mode,
        options.insecure_process_mode,
        existing.as_ref().and_then(existing_local_mode),
        options.non_interactive,
        &EngineChoice {
            selected: options.docker_engine.map(ContainerEngine::from),
            check: docker_check,
        },
    )?;

    let mut config = Value::Mapping(Mapping::new());
    set_root_paths(&mut config, &data_dir)?;
    let parsed = validate_config(&target, &config)?.1;
    // Docker mode needs its task image in the catalogue the file in force
    // names: the existing one when it is kept.
    let docker_catalog = match local_mode {
        LocalWorkMode::Docker => {
            let mapping = config
                .as_mapping_mut()
                .expect("configuration mapping checked");
            insert_text(mapping, SettingKey::LocalMode, "docker");
            insert_text(mapping, SettingKey::LocalEngine, engine.as_str());
            Some(resolved_directory(
                existing.as_ref().unwrap_or(&parsed),
                SettingKey::CatalogDir,
            )?)
        }
        // Process mode only with the consent; its description is the risk comment.
        LocalWorkMode::Process if role == InitRole::Server => {
            let mapping = config
                .as_mapping_mut()
                .expect("configuration mapping checked");
            insert_text(mapping, SettingKey::LocalMode, "process");
            insert_setting(
                mapping,
                SettingKey::LocalInsecureProcessMode,
                Value::Bool(true),
            );
            None
        }
        LocalWorkMode::Process => None,
    };
    if role == InitRole::Server {
        configure_server(&mut config, &parsed, &options, options.non_interactive)?;
    }

    let contents = validate_config(&target, &config)?.0;
    prepare_config_directory(&target)?;
    if keep_existing {
        replace_file(&target, contents.as_bytes(), 0o600)?;
    } else {
        write_new_atomic(&target, contents.as_bytes(), 0o600)?;
    }
    let task_image = docker_catalog.as_deref().map(write_runtimes).transpose()?;

    println!("Configured the {} role.", role_name(role));
    if keep_existing {
        println!(
            "Existing configuration left unchanged: {}",
            config_path.display()
        );
        println!("New defaults written to: {}", target.display());
        println!("Compare them and copy over what you want.");
    } else {
        println!("Configuration: {}", target.display());
    }
    if role == InitRole::Server {
        print_server_steps(local_mode, &target);
    }
    if role == InitRole::Frontend {
        println!(
            "Next: sign in to your server; this also saves it as client.server:\n  \
             narsor-cli auth login --server <URL>"
        );
    }
    if let Some((runtime, written)) = &task_image {
        print_docker_steps(runtime, *written);
    }
    Ok(())
}

fn path_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(CliError::failure(format!(
            "cannot inspect '{}': {error}",
            path.display()
        ))),
    }
}

/// The work mode of local tasks; the server role's is
/// [`select_server_mode`], the frontend role runs no tasks.
///
/// Without `--local-mode`, the mode the existing configuration sets
/// (`existing`) is the default: preselected at the prompt and used as it
/// is without one. With neither, it is `process`.
///
/// An explicit `--local-mode docker` is kept when Docker is not ready (with
/// a warning); a docker mode chosen at the prompt is confirmed first.
fn select_local_mode(
    role: InitRole,
    selected: Option<LocalWorkMode>,
    insecure_process_mode: bool,
    existing: Option<LocalWorkMode>,
    non_interactive: bool,
    engine: &EngineChoice<'_>,
) -> Result<(LocalWorkMode, ContainerEngine)> {
    if insecure_process_mode && role != InitRole::Server {
        return Err(CliError::usage(
            "--insecure-process-mode applies to the server role; the local role chooses its work \
             mode with --local-mode",
        ));
    }
    match (role, selected) {
        (InitRole::Local, _) => {}
        (InitRole::Frontend, Some(_)) => return Err(CliError::usage(
            "--local-mode applies to the local and server roles; the frontend role runs no tasks",
        )),
        (InitRole::Frontend, None) => return Ok((LocalWorkMode::Process, ContainerEngine::Docker)),
        (InitRole::Server, _) => {
            return select_server_mode(selected, insecure_process_mode, engine)
        }
    }
    let ask = selected.is_none() && !non_interactive && prompt::is_available();
    let mode = match selected {
        Some(mode) => mode,
        None if ask => {
            let modes = [
                (
                    LocalWorkMode::Process,
                    "process",
                    "on the host as your user",
                ),
                (
                    LocalWorkMode::Docker,
                    "docker",
                    "in a hardened container; needs rootful Docker or Podman",
                ),
            ];
            let items: Vec<(&str, &str)> =
                modes.iter().map(|(_, name, text)| (*name, *text)).collect();
            let start = modes
                .iter()
                .position(|(mode, _, _)| Some(*mode) == existing)
                .unwrap_or(0);
            modes[prompt::select("Work mode for local tasks", &items, start)?].0
        }
        None => existing.unwrap_or(LocalWorkMode::Process),
    };
    if mode == LocalWorkMode::Process {
        return Ok((mode, ContainerEngine::Docker));
    }
    confirm_docker(engine, ask)
}

/// The engine `--docker-engine` selected, if any, and how an engine is
/// checked.
struct EngineChoice<'a> {
    selected: Option<ContainerEngine>,
    check: DockerCheck<'a>,
}

/// The engine of the docker mode and its check: the selected one, else
/// the one that is ready (Docker when both are, unless `ask` lets the user
/// choose), else Docker with its reason.
fn choose_engine(
    engine: &EngineChoice<'_>,
    ask: bool,
) -> Result<(ContainerEngine, std::result::Result<String, String>)> {
    if let Some(selected) = engine.selected {
        return Ok((selected, (engine.check)(selected)));
    }
    let docker = (engine.check)(ContainerEngine::Docker);
    let podman = (engine.check)(ContainerEngine::Podman);
    Ok(match (docker, podman) {
        (Ok(docker), Ok(podman)) if ask => {
            let choices = [
                ("docker", "rootful Docker"),
                ("podman", "Podman; no root-equivalent docker group"),
            ];
            match prompt::select("Container engine", &choices, 0)? {
                1 => (ContainerEngine::Podman, Ok(podman)),
                _ => (ContainerEngine::Docker, Ok(docker)),
            }
        }
        (Ok(docker), _) => (ContainerEngine::Docker, Ok(docker)),
        (Err(_), Ok(podman)) => (ContainerEngine::Podman, Ok(podman)),
        (Err(docker), Err(_)) => (ContainerEngine::Docker, Err(docker)),
    })
}

/// The name of `engine` in messages.
fn engine_name(engine: ContainerEngine) -> &'static str {
    match engine {
        ContainerEngine::Docker => "Docker",
        ContainerEngine::Podman => "Podman",
    }
}

/// The docker mode once its engine was chosen and checked. When the engine
/// is not ready, `ask` offers the process mode instead; without it the
/// docker mode is kept, with a warning.
fn confirm_docker(
    engine: &EngineChoice<'_>,
    ask: bool,
) -> Result<(LocalWorkMode, ContainerEngine)> {
    let (chosen, check) = choose_engine(engine, ask)?;
    let name = engine_name(chosen);
    if let Some(warning) = local::host_linger_warning(chosen) {
        eprintln!("warning: {warning}");
    }
    let mode = match check {
        Ok(version) => {
            println!("{name} {version} is ready for the docker work mode.");
            LocalWorkMode::Docker
        }
        Err(reason) if ask => {
            eprintln!("{name} is not ready: {reason}");
            let choices = [
                ("No", "use the process mode"),
                (
                    "Yes",
                    "write the docker mode; fix the engine before the first task",
                ),
            ];
            match prompt::select("Write docker mode anyway?", &choices, 0)? {
                1 => LocalWorkMode::Docker,
                _ => LocalWorkMode::Process,
            }
        }
        Err(reason) => {
            eprintln!("warning: {name} is not ready: {reason}");
            eprintln!("warning: the docker mode is written; tasks do not start until {name} works");
            LocalWorkMode::Docker
        }
    };
    Ok((mode, chosen))
}

/// The work mode of a network server's local controller: docker, or
/// process with `--insecure-process-mode` only.
fn select_server_mode(
    selected: Option<LocalWorkMode>,
    insecure_process_mode: bool,
    engine: &EngineChoice<'_>,
) -> Result<(LocalWorkMode, ContainerEngine)> {
    match (selected, insecure_process_mode) {
        (Some(LocalWorkMode::Docker), true) => Err(CliError::usage(
            "--insecure-process-mode contradicts --local-mode docker",
        )),
        (_, true) => Ok((LocalWorkMode::Process, ContainerEngine::Docker)),
        (Some(LocalWorkMode::Process), false) => Err(CliError::usage(format!(
            "the server role runs tasks as processes only with --insecure-process-mode: a task \
             {PROCESS_MODE_RISK}"
        ))),
        (_, false) => confirm_docker(engine, false),
    }
}

/// The work mode of local tasks an existing configuration sets: the
/// environment variable first, then the file. A value that does not name
/// a mode is ignored.
fn existing_local_mode(file: &config::FileValues) -> Option<LocalWorkMode> {
    let value = environment_setting(SettingKey::LocalMode)
        .ok()
        .flatten()
        .or_else(|| file.get(SettingKey::LocalMode).cloned())?;
    match value {
        SettingValue::Text(text) if text == "docker" => Some(LocalWorkMode::Docker),
        SettingValue::Text(text) if text == "process" => Some(LocalWorkMode::Process),
        _ => None,
    }
}

/// `narsor-controller local docker check --engine <engine>`, run next to
/// this executable: the same check the controller makes before a
/// Docker-mode task.
fn controller_docker_check(engine: ContainerEngine) -> std::result::Result<String, String> {
    let program =
        controller_program("it checks the container engine").map_err(|error| error.message)?;
    let output = Command::new(&program)
        .args(["local", "docker", "check", "--engine", engine.as_str()])
        .output()
        .map_err(|error| format!("cannot run {}: {error}", program.display()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// The runtime file `init` writes from `example`: without the component
/// that needs a token beyond Claude Code's.
fn initial_runtime(example: &str) -> String {
    example.replace(EXAMPLE_OPTIONAL_COMPONENT, "").replacen(
        ": copy this directory, with components/, to\n# {catalog}/runtime/.",
        ", written by `narsor-cli init` from the example\n# catalogue.",
        1,
    )
}

/// The runtime directory of the catalogue. The client binaries do not
/// link the store, so this repeats `CatalogPaths::runtime_dir` of
/// `narsor-store` (a test keeps the two equal).
fn runtime_dir(catalog: &Path) -> PathBuf {
    catalog.join("runtime")
}

/// A runtime file `catalog` already has, also one of an older version.
fn existing_runtime_file(catalog: &Path) -> Result<Option<PathBuf>> {
    let names = OLD_RUNTIME_FILES
        .into_iter()
        .chain(EXAMPLE_RUNTIMES.iter().map(|(name, _)| *name));
    for file in names.map(|name| runtime_dir(catalog).join(name)) {
        if path_exists(&file)? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// Writes both runtime files and the example's components into
/// `catalog/runtime/` when the catalogue has no runtime file. Returns the
/// file of the tasks' runtime, or the existing file, and whether it was
/// written now. An existing file is never replaced.
fn write_runtimes(catalog: &Path) -> Result<(PathBuf, bool)> {
    if let Some(existing) = existing_runtime_file(catalog)? {
        return Ok((existing, false));
    }
    let runtime_dir = runtime_dir(catalog);
    for (path, text) in EXAMPLE_COMPONENTS {
        let target = runtime_dir.join(path);
        if path_exists(&target)? {
            println!("Left unchanged: {}", target.display());
        } else {
            write_new_atomic(&target, text.as_bytes(), 0o644)?;
        }
    }
    for (name, example) in EXAMPLE_RUNTIMES {
        write_new_atomic(
            &runtime_dir.join(name),
            initial_runtime(example).as_bytes(),
            0o644,
        )?;
    }
    Ok((runtime_dir.join(RUNNER_FILE), true))
}

fn print_docker_steps(runtime: &Path, runtime_written: bool) {
    if runtime_written {
        println!("Runtime of tasks: {}", runtime.display());
    } else {
        println!(
            "Existing runtime file left unchanged: {}",
            runtime.display()
        );
    }
    if OLD_RUNTIME_FILES.iter().any(|name| runtime.ends_with(name)) {
        println!(
            "It has the format of an older Narsor, which is not read any more: \
             `narsor-cli image check` says how to move it."
        );
    }
    println!("\nNext steps for the docker work mode:");
    println!("  1. claude setup-token   (prints a long-lived token; save it to a file)");
    println!("  2. narsor-cli secret set {CLAUDE_TOKEN_SECRET} --runtime runner < token-file");
    println!(
        "  3. Add the components your tasks need to {RUNNER_FILE}, and those of your automations \
         to runtime-automation.yaml"
    );
    println!("See docs/user/local-docker.md.");
}

fn select_role(role: Option<InitRole>, non_interactive: bool) -> Result<InitRole> {
    if let Some(role) = role {
        return Ok(role);
    }
    if non_interactive {
        return Err(CliError::usage(
            "non-interactive configuration requires --role local, frontend, or server",
        ));
    }
    if !prompt::is_available() {
        return Err(CliError::usage(
            "interactive configuration needs a terminal; provide --non-interactive and --role",
        ));
    }
    let roles = [
        (
            InitRole::Local,
            "Local",
            "TUI, CLI, server and controller on this machine",
        ),
        (
            InitRole::Frontend,
            "Frontend",
            "TUI and CLI for a separately operated server",
        ),
        (
            InitRole::Server,
            "Server",
            "network server, controller and runner",
        ),
    ];
    let items: Vec<(&str, &str)> = roles.iter().map(|(_, name, text)| (*name, *text)).collect();
    Ok(roles[prompt::select("Role", &items, 0)?].0)
}

/// The root directory for all Narsor data. Without `--data-dir` it is asked
/// for (default `~/.narsor`), unless `use_default` says to take the default.
fn select_data_directory(selected: Option<PathBuf>, use_default: bool) -> Result<PathBuf> {
    if let Some(path) = selected {
        return absolute_path(&prompt::expand_tilde(&path.to_string_lossy()));
    }
    let default = default_data_dir()?;
    if use_default {
        return absolute_path(&default);
    }
    let label = "Narsor data directory (Tab completes, Enter accepts)";
    let answer = if prompt::is_available() {
        prompt::input_path(label, DEFAULT_DATA_DIR_TEXT)?
    } else {
        prompt_with_default(
            &format!("Narsor data directory [{DEFAULT_DATA_DIR_TEXT}]: "),
            DEFAULT_DATA_DIR_TEXT,
        )?
    };
    if answer.trim().is_empty() {
        return absolute_path(&default);
    }
    absolute_path(&prompt::expand_tilde(answer.trim()))
}

fn select_config_path(
    explicit: Option<PathBuf>,
    global_config: Option<&Path>,
    non_interactive: bool,
) -> Result<PathBuf> {
    if let Some(explicit) = explicit {
        if global_config.is_some_and(|global| global != explicit) {
            return Err(CliError::usage(
                "--config and --config-file name different files; use only one",
            ));
        }
        return select_writable_config_path(absolute_path(&explicit)?, false, non_interactive);
    }
    if let Some(global) = global_config {
        return select_writable_config_path(absolute_path(global)?, false, non_interactive);
    }
    let resolution = ConfigCascade::new(None)
        .resolve()
        .map_err(|error| CliError::failure(error.to_string()))?;
    if let Some(path) = resolution.path() {
        return select_writable_config_path(absolute_path(path)?, true, non_interactive);
    }
    absolute_path(&default_config_path()?)
}

fn select_writable_config_path(
    path: PathBuf,
    inferred: bool,
    non_interactive: bool,
) -> Result<PathBuf> {
    if config_parent_is_writable(&path)? {
        return Ok(path);
    }
    if inferred && !non_interactive {
        let alternate = prompt_required(
            &format!(
                "Configuration '{}' is not writable. Enter an alternate config file path: ",
                path.display()
            ),
            "config-file",
        )?;
        let alternate = absolute_path(Path::new(&alternate))?;
        if config_parent_is_writable(&alternate)? {
            return Ok(alternate);
        }
        return Err(CliError::failure(format!(
            "configuration directory for '{}' is not writable",
            alternate.display()
        )));
    }
    Err(CliError::failure(format!(
        "configuration '{}' is not writable; retry with --config-file PATH",
        path.display()
    )))
}

fn config_parent_is_writable(path: &Path) -> Result<bool> {
    let parent = path.parent().ok_or_else(|| {
        CliError::failure(format!(
            "configuration path '{}' has no parent directory",
            path.display()
        ))
    })?;
    if !parent.exists() {
        return Ok(true);
    }
    if !parent.is_dir() {
        return Err(CliError::failure(format!(
            "configuration parent '{}' is not a directory",
            parent.display()
        )));
    }
    let probe = temporary_path(path, "probe")?;
    let file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&probe)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(false),
        Err(error) => {
            return Err(CliError::failure(format!(
                "cannot check configuration directory '{}': {error}",
                parent.display()
            )))
        }
    };
    drop(file);
    fs::remove_file(&probe).map_err(|error| {
        CliError::failure(format!(
            "cannot remove configuration write-check file '{}': {error}",
            probe.display()
        ))
    })?;
    Ok(true)
}

fn prepare_config_directory(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        CliError::failure(format!(
            "configuration path '{}' has no parent directory",
            path.display()
        ))
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        CliError::failure(format!(
            "cannot create configuration directory '{}': {error}",
            parent.display()
        ))
    })?;
    if !config_parent_is_writable(path)? {
        return Err(CliError::failure(format!(
            "configuration directory '{}' is not writable",
            parent.display()
        )));
    }
    Ok(())
}

/// Renders the file and parses it back with every section in scope, so
/// what is written is exactly what was checked.
fn validate_config(path: &Path, config: &Value) -> Result<(String, config::FileValues)> {
    let text = render_config(config);
    let parsed = config::file::parse(path, &text, &Scope::ALL)
        .into_result()
        .map_err(|errors| {
            CliError::failure(
                errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        })?;
    Ok((text, parsed))
}

/// Optional settings with their built-in values, written as comments so the
/// file documents what can be tuned without changing behaviour.
const OPTIONAL_SETTINGS: &[(SettingKey, &str, &str)] = &[
    (
        SettingKey::AgentHarness,
        "claude-code",
        "Agent harness used by actions that name none.",
    ),
    (
        SettingKey::AgentArgs,
        "{}",
        "Extra arguments by harness; one list item is one argument; they win over Narsor's own. Example:\n\
         \x20 claude:\n\
         \x20   - --dangerously-skip-permissions\n\
         \x20   - --extra_param\n\
         \x20   - extra param value",
    ),
    (
        SettingKey::MaxConcurrentTasks,
        "none",
        "Tasks processed at once across all backends (replaces backend limits), or none.",
    ),
    (
        SettingKey::SlotReleaseGrace,
        "300",
        "Seconds a task waiting for input or failed keeps its slot (1 to 86400).",
    ),
    (
        SettingKey::SlotReleaseReadExtension,
        "180",
        "Seconds a read of the task's details adds to that wait.",
    ),
    (
        SettingKey::SlotReaderIdle,
        "120",
        "Seconds without a read after which a reader no longer extends the wait.",
    ),
    (
        SettingKey::UsageWaitRetry,
        "900",
        "Seconds before a task stopped on a usage limit without a reset time is tried again.",
    ),
    (
        SettingKey::UsageWaitMargin,
        "60",
        "Seconds after a reported usage-limit reset before the task resumes.",
    ),
    (
        SettingKey::ConductorModel,
        "\"\"",
        "Model tier of the conductor (small, medium, large, max); empty is the harness's default.",
    ),
    (
        SettingKey::ConductorEffort,
        "\"\"",
        "Effort of the conductor (low, medium, high, max); empty is the harness's default.",
    ),
    (
        SettingKey::LogLevel,
        "off",
        "off, error, warn, info, debug or trace (RUST_LOG wins).",
    ),
    (
        SettingKey::TuiRefreshInterval,
        "10",
        "Seconds between automatic TUI refreshes, or none.",
    ),
    (
        SettingKey::DefaultProfile,
        "default",
        "Profile a new task uses when it names none.",
    ),
    (
        SettingKey::LocalHome,
        "host",
        "HOME for local tasks' tools: host or private.",
    ),
    (
        SettingKey::LocalWorkspaceRoots,
        "[]",
        "Host directories a local task may use as workspace.",
    ),
    (
        SettingKey::LocalCodexHome,
        "\"\"",
        "CODEX_HOME for local tasks; empty leaves it to the harness.",
    ),
    (
        SettingKey::LocalClaudeConfigDir,
        "\"\"",
        "CLAUDE_CONFIG_DIR for local tasks; empty leaves it to the harness.",
    ),
    (
        SettingKey::LocalClaudeProfileSource,
        "\"\"",
        "Claude Code profile copied into local tasks before each start.",
    ),
    (
        SettingKey::LocalMode,
        "process",
        "How local tasks run: process (on the host) or docker (in a container; HOME is private).",
    ),
    (
        SettingKey::LocalEngine,
        "docker",
        "Container engine of the docker mode: docker (rootful) or podman (rootless or rootful).",
    ),
    (
        SettingKey::LocalInsecureProcessMode,
        "false",
        "true lets the local controller of a network server run tasks as processes: a task then \
         runs as the server's account and can read the server's state, other tasks and the \
         automation secrets.",
    ),
    (
        SettingKey::LocalControllerWorkspaceRoots,
        "[]",
        "Host directories a task of this local controller may use as workspace; not set: \
         server.local_workspace_roots.",
    ),
    (
        SettingKey::LocalControllerCatalog,
        "\"\"",
        "Catalogue this local controller reads runtime files and profiles from; empty: the \
         server's catalogue.",
    ),
    (
        SettingKey::LocalRemoteRepositories,
        "approve",
        "With a server on another machine: approve (a task waits until each repository address \
         is approved with narsor-cli repository-address approve) or trust (clone every address).",
    ),
    (
        SettingKey::CorsAllowedOrigins,
        "[]",
        "Browser origins allowed to call the API.",
    ),
    (
        SettingKey::ServerMode,
        "trusted",
        "trusted (loopback) or network (OIDC); see the server role.",
    ),
    (
        SettingKey::ServerController,
        "local",
        "local (the server starts its own local controller) or external (a controller enrolls from \
         outside); a network server needs it set.",
    ),
    (
        SettingKey::ServerBind,
        "127.0.0.1:0",
        "Address the server listens on.",
    ),
    (
        SettingKey::ServerInternalBind,
        "\"\"",
        "Address of the internal listener for controllers, runners and the observer worker (network mode); empty is none.",
    ),
    (
        SettingKey::OidcClientId,
        "\"\"",
        "OIDC client id the CLI login uses; empty publishes no login configuration.",
    ),
    (
        SettingKey::OidcClientScopes,
        "[]",
        "Scopes the CLI login asks for; empty is openid and offline_access.",
    ),
    (
        SettingKey::OidcClientExtraParams,
        "[]",
        "Extra authorization parameters of the CLI login, key=value (an audience, for example).",
    ),
    (
        SettingKey::OidcClientRedirectUri,
        "\"\"",
        "Loopback redirect URI of the CLI login; empty is http://127.0.0.1/callback on any port.",
    ),
    (
        SettingKey::OwnerClaim,
        "sub",
        "Token claim the owner rule compares with server.owner_value (network mode).",
    ),
    (
        SettingKey::OwnerValue,
        "\"\"",
        "Value of server.owner_claim that makes a token the owner's; empty is no owner rule.",
    ),
    (
        SettingKey::OwnerMatch,
        "first_binding",
        "first_binding (the first matching identity becomes the owner) or every_request.",
    ),
    (
        SettingKey::BootstrapEnrollmentName,
        "\"\"",
        "Name of the bootstrap-enrolled controller identity.",
    ),
    (
        SettingKey::BootstrapEnrollmentCodeFile,
        "\"\"",
        "File with the pre-shared bootstrap enrollment code (network mode); empty is none. Read only until the server has a controller.",
    ),
    (
        SettingKey::GatewaySecretFile,
        "\"\"",
        "File with the secret the platform gateway presents on the internal status routes; read per request; empty: no such routes.",
    ),
    (
        SettingKey::ObserverEnabled,
        "false",
        "When true, automations run (a worker of the server's own needs server.observer.script_user; see the installation guide).",
    ),
    (
        SettingKey::ObserverPlacement,
        "\"\"",
        "Who runs the observer worker: server, or task_image (the controller, on the published image of runtime-automation); empty follows the controller.",
    ),
    (
        SettingKey::ObserverServerUrl,
        "\"\"",
        "API URL for the observer worker and its scripts; empty is the server's own address (not in network mode).",
    ),
    (
        SettingKey::ObserverSecretsDir,
        "\"\"",
        "Directory with the secrets of the automations: one file per secret name (narsor-cli secret set <name> --runtime automation); empty: a directory of its own below server.state.",
    ),
    (
        SettingKey::ObserverScriptUser,
        "\"\"",
        "System user the scripts of the server's own worker run as; must not be the server's.",
    ),
    (
        SettingKey::ObserverInsecureSameUser,
        "false",
        "true runs observer scripts as the server's own user, without isolation: for a trial only.",
    ),
    (
        SettingKey::WebBind,
        "127.0.0.1:8484",
        "Address narsor-web (the browser interface) listens on; loopback only.",
    ),
    (
        SettingKey::WebUpstream,
        "local",
        "Server narsor-web passes the API to: local (the local daemon) or the server's URL.",
    ),
    (
        SettingKey::WebToken,
        "server",
        "Whose token narsor-web sends: server (its own; the browser gets a session token) or passthrough (the browser's).",
    ),
    (
        SettingKey::WebImageCheck,
        "true",
        "true lets narsor-web check the task image for updates on its own and offer the build.",
    ),
    (
        SettingKey::ClientServer,
        "\"\"",
        "HTTPS URL of the server narsor, narsor-cli and narsor-web use when no --server or NARSOR_SERVER is given; empty is the local daemon. narsor-cli auth login --server saves it.",
    ),
    (
        SettingKey::ClientImageCheckInterval,
        "24h",
        "How often narsor, narsor-cli and narsor-web check the task image for updates at most; off turns the automatic check off.",
    ),
    (
        SettingKey::ClientImageRegistry,
        "\"\"",
        "Registry prefix a task image is pushed to when the instance needs a registry image, for example registry.example/team; empty is not set.",
    ),
];

/// Settings never suggested as commented defaults: `init` writes the root
/// and the directories itself, and the network-mode ones belong to the
/// server role only (trusted mode refuses them, so a commented default would
/// mislead). Their descriptions go above them when the file writes them.
const INSTALLER_SETTINGS: &[(SettingKey, &str)] = &[
    (
        SettingKey::GlobalRoot,
        "Base directory of the installation; relative server directories are joined to it.",
    ),
    (
        SettingKey::CatalogDir,
        "Catalogue directory (workflows, backends, profiles), relative to global.root.",
    ),
    (
        SettingKey::StateDir,
        "Server state directory (database, daemon files), relative to global.root.",
    ),
    (
        SettingKey::WorkDir,
        "Directory for task workspaces, relative to global.root.",
    ),
    (
        SettingKey::OidcIssuer,
        "HTTPS OIDC issuer that signs the users' tokens (network mode).",
    ),
    (
        SettingKey::OidcAudience,
        "Audience the users' tokens must carry (network mode).",
    ),
    (
        SettingKey::OwnerSubject,
        "OIDC subject of the installation owner (network mode).",
    ),
    (
        SettingKey::TlsTermination,
        "Where TLS ends: proxy (a TLS-terminating proxy in front of the server).",
    ),
    (
        SettingKey::TrustedProxies,
        "Addresses or CIDRs of the TLS-terminating proxies the server trusts.",
    ),
];

/// One setting of the generated file: written with a value, or shown as a
/// commented-out default.
struct Entry {
    setting: SettingKey,
    segments: Vec<&'static str>,
    line: EntryLine,
}

enum EntryLine {
    Written(WrittenValue),
    Default(&'static str),
}

/// A written value: a scalar or an empty collection on the key line, or a
/// block whose lines go under the key, one level deeper.
enum WrittenValue {
    Inline(String),
    Block(Vec<String>),
}

impl Entry {
    fn is_written(&self) -> bool {
        matches!(self.line, EntryLine::Written(_))
    }
}

/// The generated file: one tree in registry order, each section holding its
/// written settings and, as comments in their place, the remaining defaults.
/// A section or group with nothing written is itself commented out, so
/// removing every `# ` in front of a key still gives a valid file.
fn render_config(config: &Value) -> String {
    let mapping = config.as_mapping().expect("configuration mapping checked");
    let mut text = String::from(
        "# Narsor configuration generated by `narsor-cli init`.\n\
         # Lines starting with `# key:` show the default value; remove the `# ` to change it.\n\
         # Every setting can also be given as a NARSOR_<SECTION>__<KEY> environment variable;\n\
         # a group adds one more level, e.g. NARSOR_SERVER__OIDC__ISSUER for server.oidc.issuer.\n",
    );
    for section in Section::ALL {
        let entries: Vec<Entry> = SettingKey::ALL
            .into_iter()
            .filter(|setting| setting.section() == section)
            .filter_map(|setting| entry_of(mapping, setting))
            .collect();
        if !entries.is_empty() {
            text.push('\n');
            render_group(&mut text, &entries, 0);
        }
    }
    text
}

fn entry_of(mapping: &Mapping, setting: SettingKey) -> Option<Entry> {
    let line = match setting_in(mapping, setting) {
        Some(value) => EntryLine::Written(written_value(value)),
        None => EntryLine::Default(default_of(mapping, setting)?),
    };
    Some(Entry {
        setting,
        segments: setting.segments().collect(),
        line,
    })
}

/// The commented default of a setting. With the docker mode written, the
/// HOME suggested is `private`: a container never gets the host's HOME, and
/// an uncommented `host` would stop the daemon.
fn default_of(mapping: &Mapping, setting: SettingKey) -> Option<&'static str> {
    let docker =
        setting_in(mapping, SettingKey::LocalMode).and_then(Value::as_str) == Some("docker");
    if setting == SettingKey::LocalHome && docker {
        return Some("private");
    }
    OPTIONAL_SETTINGS
        .iter()
        .find(|(key, _, _)| *key == setting)
        .map(|(_, default, _)| *default)
}

/// Renders entries that share their first `depth` segments, grouping the
/// consecutive ones that share the next segment.
fn render_group(text: &mut String, entries: &[Entry], depth: usize) {
    let indent = "  ".repeat(depth);
    let mut rest = entries;
    while let Some(first) = rest.first() {
        let name = first.segments[depth];
        let size = rest
            .iter()
            .take_while(|entry| entry.segments[depth] == name)
            .count();
        let (group, next) = rest.split_at(size);
        if first.segments.len() == depth + 1 {
            for line in description_of(first.setting).lines() {
                text.push_str(&format!("{indent}# {line}\n"));
            }
            text.push_str(&format!("{indent}# Env: {}\n", first.setting.env_var()));
            match &first.line {
                EntryLine::Written(WrittenValue::Inline(value)) => {
                    text.push_str(&format!("{indent}{name}: {value}\n"))
                }
                EntryLine::Written(WrittenValue::Block(lines)) => {
                    text.push_str(&format!("{indent}{name}:\n"));
                    for line in lines {
                        text.push_str(&format!("{indent}  {line}\n"));
                    }
                }
                EntryLine::Default(default) => {
                    text.push_str(&format!("{indent}# {name}: {default}\n"))
                }
            }
        } else {
            let mark = if group.iter().any(Entry::is_written) {
                ""
            } else {
                "# "
            };
            text.push_str(&format!("{indent}{mark}{name}:\n"));
            render_group(text, group, depth + 1);
        }
        rest = next;
    }
}

/// The description of a setting; it may span several lines.
fn description_of(setting: SettingKey) -> &'static str {
    OPTIONAL_SETTINGS
        .iter()
        .find(|(key, _, _)| *key == setting)
        .map(|(_, _, description)| *description)
        .or_else(|| {
            INSTALLER_SETTINGS
                .iter()
                .find(|(key, _)| *key == setting)
                .map(|(_, description)| *description)
        })
        .unwrap_or_default()
}

/// A value in YAML block style: lists and maps one item per line, so an
/// operator can extend them by hand.
fn written_value(value: &Value) -> WrittenValue {
    match value {
        Value::Sequence(items) if !items.is_empty() => {
            WrittenValue::Block(items.iter().flat_map(sequence_item_lines).collect())
        }
        Value::Mapping(entries) if !entries.is_empty() => WrittenValue::Block(
            entries
                .iter()
                .flat_map(|(key, value)| mapping_entry_lines(key, value))
                .collect(),
        ),
        Value::Sequence(_) => WrittenValue::Inline("[]".to_string()),
        Value::Mapping(_) => WrittenValue::Inline("{}".to_string()),
        scalar => WrittenValue::Inline(scalar_yaml(scalar)),
    }
}

/// `- item`; a compound item continues on the following lines, aligned
/// under its first line.
fn sequence_item_lines(item: &Value) -> Vec<String> {
    match written_value(item) {
        WrittenValue::Inline(text) => vec![format!("- {text}")],
        WrittenValue::Block(lines) => lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| match index {
                0 => format!("- {line}"),
                _ => format!("  {line}"),
            })
            .collect(),
    }
}

/// `key: value`, or `key:` with the compound value one level deeper.
fn mapping_entry_lines(key: &Value, value: &Value) -> Vec<String> {
    let key = scalar_yaml(key);
    match written_value(value) {
        WrittenValue::Inline(text) => vec![format!("{key}: {text}")],
        WrittenValue::Block(lines) => std::iter::once(format!("{key}:"))
            .chain(lines.into_iter().map(|line| format!("  {line}")))
            .collect(),
    }
}

/// A scalar as YAML, quoted only where YAML needs it.
fn scalar_yaml(scalar: &Value) -> String {
    serde_yaml::to_string(scalar)
        .map(|text| text.trim_end().to_string())
        .unwrap_or_default()
}

/// Writes `global.root` and the three server directories relative to it,
/// so an init-ed installation keeps `catalog`, `state` and `work` under the
/// root. A setting the environment already gives is left out.
fn set_root_paths(config: &mut Value, root: &Path) -> Result<()> {
    let mapping = config
        .as_mapping_mut()
        .expect("configuration mapping checked");
    for (key, value) in [
        (SettingKey::GlobalRoot, root.to_string_lossy().into_owned()),
        (SettingKey::CatalogDir, "catalog".to_string()),
        (SettingKey::StateDir, "state".to_string()),
        (SettingKey::WorkDir, "work".to_string()),
    ] {
        if environment_setting(key)?.is_none() {
            insert_setting(mapping, key, Value::String(value));
        }
    }
    Ok(())
}

fn configure_server(
    config: &mut Value,
    parsed: &config::FileValues,
    options: &InitOptions,
    non_interactive: bool,
) -> Result<()> {
    if non_interactive {
        let mut missing = Vec::new();
        for (setting, provided, label) in [
            (
                SettingKey::ServerBind,
                options.server_bind.as_deref(),
                "server-bind",
            ),
            (
                SettingKey::OidcIssuer,
                options.oidc_issuer.as_deref(),
                "oidc-issuer",
            ),
            (
                SettingKey::OidcAudience,
                options.oidc_audience.as_deref(),
                "oidc-audience",
            ),
        ] {
            if provided.is_none() && setting_is_missing(parsed, setting)? {
                missing.push(format!("--{label}"));
            }
        }
        if options.trusted_proxies.is_empty()
            && setting_is_missing(parsed, SettingKey::TrustedProxies)?
        {
            missing.push("--trusted-proxy".to_string());
        }
        if !missing.is_empty() {
            return Err(CliError::usage(format!(
                "non-interactive server installation is missing: {}",
                missing.join(", ")
            )));
        }
    }

    let mapping = config
        .as_mapping_mut()
        .expect("configuration mapping checked");
    require_fixed_setting(
        mapping,
        parsed,
        SettingKey::ServerMode,
        "network",
        "server.mode",
    )?;
    require_fixed_setting(
        mapping,
        parsed,
        SettingKey::TlsTermination,
        "proxy",
        "server.tls.termination",
    )?;
    // The network server starts its own local controller.
    require_fixed_setting(
        mapping,
        parsed,
        SettingKey::ServerController,
        "local",
        "server.controller",
    )?;

    let bind = get_or_prompt(
        parsed,
        SettingKey::ServerBind,
        options.server_bind.as_deref(),
        "server-bind",
        non_interactive,
    )?;
    let bind_value =
        config::file::value_from_text(SettingKey::ServerBind, &bind).map_err(CliError::usage)?;
    reject_loopback_bind(&bind)?;
    let existing_bind = effective_setting(parsed, SettingKey::ServerBind)?;
    if let Some(existing) = &existing_bind {
        if existing != &bind_value {
            return Err(CliError::usage(format!(
                "server-bind '{bind}' contradicts the existing server.bind value '{existing}'"
            )));
        }
    } else {
        insert_text(mapping, SettingKey::ServerBind, &bind);
    }

    for (setting, provided, label) in [
        (
            SettingKey::OidcIssuer,
            options.oidc_issuer.as_deref(),
            "oidc-issuer",
        ),
        (
            SettingKey::OidcAudience,
            options.oidc_audience.as_deref(),
            "oidc-audience",
        ),
    ] {
        let value = get_or_prompt(parsed, setting, provided, label, non_interactive)?;
        let validated = config::file::value_from_text(setting, &value).map_err(CliError::usage)?;
        if value.trim().is_empty() {
            return Err(CliError::usage(format!("--{label} must not be empty")));
        }
        if matches!(setting, SettingKey::OidcIssuer) && !value.starts_with("https://") {
            return Err(CliError::usage("server-mode OIDC issuer must use HTTPS"));
        }
        let current = effective_setting(parsed, setting)?;
        if current
            .as_ref()
            .is_some_and(|existing| existing != &validated)
        {
            return Err(CliError::usage(format!(
                "--{label} contradicts the existing {} value",
                setting.key()
            )));
        }
        if current.is_none() {
            insert_text(mapping, setting, &value);
        }
    }

    let proxy_setting = effective_setting(parsed, SettingKey::TrustedProxies)?;
    let proxies = if options.trusted_proxies.is_empty() {
        proxy_setting
            .as_ref()
            .and_then(SettingValue::as_text)
            .map(config::file::split_list)
    } else {
        Some(options.trusted_proxies.clone())
    };
    let proxies = match proxies {
        Some(proxies) if !proxies.is_empty() => proxies,
        _ if non_interactive => {
            return Err(CliError::usage(
                "non-interactive server installation requires --trusted-proxy (one or more IPs or CIDRs)",
            ))
        }
        _ => config::file::split_list(&prompt_required("Trusted proxy IP or CIDR: ", "trusted-proxy")?),
    };
    let proxy_text = proxies.join(",");
    let proxy_value = config::file::value_from_text(SettingKey::TrustedProxies, &proxy_text)
        .map_err(CliError::usage)?;
    if proxy_setting
        .as_ref()
        .is_some_and(|existing| existing != &proxy_value)
    {
        return Err(CliError::usage(
            "--trusted-proxy contradicts the existing server.tls.trusted_proxies setting",
        ));
    }
    if proxy_setting.is_none() {
        let sequence = proxies
            .iter()
            .cloned()
            .map(Value::String)
            .collect::<Vec<_>>();
        insert_setting(
            mapping,
            SettingKey::TrustedProxies,
            Value::Sequence(sequence),
        );
    }

    Ok(())
}

/// A server directory as the server will use it: a relative value is joined
/// to `global.root`, the way configuration resolution does it.
fn resolved_directory(parsed: &config::FileValues, setting: SettingKey) -> Result<PathBuf> {
    let path_of = |setting: SettingKey| -> Result<PathBuf> {
        Ok(effective_setting(parsed, setting)?
            .unwrap_or_else(|| setting.built_in())
            .as_path()
            .map(Path::to_path_buf)
            .unwrap_or_default())
    };
    let directory = path_of(setting)?;
    if directory.is_absolute() {
        return Ok(directory);
    }
    absolute_path(&path_of(SettingKey::GlobalRoot)?.join(directory))
}

fn require_fixed_setting(
    mapping: &mut Mapping,
    parsed: &config::FileValues,
    setting: SettingKey,
    expected: &str,
    label: &str,
) -> Result<()> {
    let expected_value =
        config::file::value_from_text(setting, expected).map_err(CliError::failure)?;
    let existing = effective_setting(parsed, setting)?;
    if let Some(existing) = existing {
        if existing != expected_value {
            return Err(CliError::usage(format!(
                "server role requires {label}: {expected}; existing value is '{existing}'"
            )));
        }
    } else {
        insert_text(mapping, setting, expected);
    }
    Ok(())
}

fn get_or_prompt(
    parsed: &config::FileValues,
    setting: SettingKey,
    provided: Option<&str>,
    label: &str,
    non_interactive: bool,
) -> Result<String> {
    let existing = effective_setting(parsed, setting)?.map(|value| value.to_string());
    match (provided, existing) {
        (Some(provided), Some(existing)) if provided != existing => Err(CliError::usage(format!(
            "--{label} contradicts the existing {} value '{existing}'",
            setting.key()
        ))),
        (Some(provided), _) => Ok(provided.to_string()),
        (_, Some(existing)) => Ok(existing),
        (None, None) if non_interactive => Err(CliError::usage(format!(
            "non-interactive server installation is missing --{label}"
        ))),
        (None, None) => prompt_required(&format!("{}: ", setting.key()), label),
    }
}

fn setting_is_missing(parsed: &config::FileValues, setting: SettingKey) -> Result<bool> {
    match effective_setting(parsed, setting)? {
        None => Ok(true),
        Some(SettingValue::Text(value)) => Ok(value.trim().is_empty()),
        Some(_) => Ok(false),
    }
}

fn environment_setting(setting: SettingKey) -> Result<Option<SettingValue>> {
    let variable = setting.env_var();
    let Some(value) = env::var(&variable)
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return Ok(None);
    };
    config::file::value_from_text(setting, &value)
        .map(Some)
        .map_err(|message| CliError::failure(format!("environment variable {variable}: {message}")))
}

fn effective_setting(
    parsed: &config::FileValues,
    setting: SettingKey,
) -> Result<Option<SettingValue>> {
    Ok(environment_setting(setting)?.or_else(|| parsed.get(setting).cloned()))
}

fn insert_text(mapping: &mut Mapping, setting: SettingKey, value: &str) {
    insert_setting(mapping, setting, Value::String(value.to_string()));
}

/// Writes one setting at its place in the tree, creating the sections and
/// groups on the way.
fn insert_setting(mapping: &mut Mapping, setting: SettingKey, value: Value) {
    let segments: Vec<&str> = setting.segments().collect();
    let (leaf, groups) = segments.split_last().expect("a path has a leaf");
    let mut node = mapping;
    for group in groups {
        let entry = node
            .entry(Value::String((*group).to_string()))
            .or_insert_with(|| Value::Mapping(Mapping::new()));
        if !entry.is_mapping() {
            *entry = Value::Mapping(Mapping::new());
        }
        node = entry
            .as_mapping_mut()
            .expect("a group was just made a mapping");
    }
    node.insert(Value::String((*leaf).to_string()), value);
}

/// The raw value of one setting in the tree, if the mapping writes it.
fn setting_in(mapping: &Mapping, setting: SettingKey) -> Option<&Value> {
    let mut segments = setting.segments();
    let first = mapping.get(segments.next()?)?;
    segments.try_fold(first, |node, segment| node.as_mapping()?.get(segment))
}

fn reject_loopback_bind(bind: &str) -> Result<()> {
    let (host, _) = bind
        .rsplit_once(':')
        .ok_or_else(|| CliError::usage("server bind must be written as HOST:PORT"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = host
        .parse::<std::net::IpAddr>()
        .map(|address| address.is_loopback())
        .unwrap_or_else(|_| host.eq_ignore_ascii_case("localhost"));
    if loopback {
        return Err(CliError::usage(
            "server role cannot bind to loopback; use an address reachable only through the corporate network proxy",
        ));
    }
    Ok(())
}

/// Replaces the regular file at `path` atomically; the new file gets `mode`.
pub(super) fn replace_file(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        CliError::failure(format!(
            "configuration path '{}' has no parent directory",
            path.display()
        ))
    })?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(CliError::failure(format!(
                "'{}' is not a regular file; refusing to replace it",
                path.display()
            )))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CliError::failure(format!(
                "cannot inspect '{}': {error}",
                path.display()
            )))
        }
    }
    let temporary = temporary_path(path, "tmp")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .map_err(|error| {
            CliError::failure(format!(
                "cannot create temporary file '{}': {error}",
                temporary.display()
            ))
        })?;
    // The mode exactly, whatever the umask: an edited file keeps its own.
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|error| {
            CliError::failure(format!(
                "cannot set the mode of '{}': {error}",
                temporary.display()
            ))
        })?;
    file.write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            CliError::failure(format!("cannot write '{}': {error}", temporary.display()))
        })?;
    fs::rename(&temporary, path).map_err(|error| {
        CliError::failure(format!("cannot replace '{}': {error}", path.display()))
    })?;
    sync_directory(parent)
}

/// Creates the file at `path` atomically; it fails when the file exists.
pub(super) fn write_new_atomic(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        CliError::failure(format!("path '{}' has no parent directory", path.display()))
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        CliError::failure(format!(
            "cannot create directory '{}': {error}",
            parent.display()
        ))
    })?;
    let temporary = temporary_path(path, "tmp")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .map_err(|error| {
            CliError::failure(format!(
                "cannot create temporary file '{}': {error}",
                temporary.display()
            ))
        })?;
    file.write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            CliError::failure(format!("cannot write '{}': {error}", temporary.display()))
        })?;
    fs::hard_link(&temporary, path).map_err(|error| {
        CliError::failure(format!("cannot create '{}': {error}", path.display()))
    })?;
    fs::remove_file(&temporary).map_err(|error| {
        CliError::failure(format!(
            "cannot remove temporary file '{}': {error}",
            temporary.display()
        ))
    })?;
    sync_directory(parent)
}

fn temporary_path(path: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = path.parent().ok_or_else(|| {
        CliError::failure(format!("path '{}' has no parent directory", path.display()))
    })?;
    let name = path
        .file_name()
        .ok_or_else(|| CliError::failure(format!("path '{}' has no file name", path.display())))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| CliError::failure(format!("system clock error: {error}")))?
        .as_nanos();
    Ok(parent.join(format!(
        "{}.{}.{}.{}",
        name.to_string_lossy(),
        suffix,
        std::process::id(),
        stamp
    )))
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| {
            CliError::failure(format!(
                "cannot flush directory '{}': {error}",
                path.display()
            ))
        })
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn print_server_steps(mode: LocalWorkMode, config_path: &Path) {
    if mode == LocalWorkMode::Process {
        eprintln!(
            "warning: tasks run as processes ({}: true): a task {PROCESS_MODE_RISK}",
            SettingKey::LocalInsecureProcessMode
        );
    }
    println!(
        "Start the network server: narsor-server --config {}",
        shell_quote(&config_path.to_string_lossy())
    );
    println!("It starts its own local controller; no controller is started by hand.");
}

fn prompt_required(label: &str, name: &str) -> Result<String> {
    loop {
        let value = prompt(label)?;
        if !value.trim().is_empty() {
            return Ok(value.trim().to_string());
        }
        eprintln!("{name} is required.");
    }
}

fn prompt_with_default(label: &str, default: &str) -> Result<String> {
    let answer = prompt(label)?;
    Ok(if answer.trim().is_empty() {
        default.to_string()
    } else {
        answer.trim().to_string()
    })
}

fn prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    io::stderr()
        .flush()
        .map_err(|error| CliError::failure(format!("could not display prompt: {error}")))?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|error| CliError::failure(format!("could not read answer: {error}")))?;
    Ok(answer.trim().to_string())
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|error| {
        CliError::failure(format!("cannot resolve path '{}': {error}", path.display()))
    })
}

const DEFAULT_DATA_DIR_TEXT: &str = "~/.narsor";

fn default_data_dir() -> Result<PathBuf> {
    Ok(home_dir()?.join(".narsor"))
}

fn default_config_path() -> Result<PathBuf> {
    if let Some(path) = env::var_os("XDG_CONFIG_HOME").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path).join("narsor/config.yaml"));
    }
    Ok(home_dir()?.join(".config/narsor/config.yaml"))
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| CliError::failure("HOME is not set; provide explicit installation paths"))
}

/// Removes the configuration file, its backups and the data directory.
///
/// Directories named by the configuration but outside the data directory are
/// reported and left in place: only the directory `init` itself chooses is
/// treated as owned by Narsor.
pub fn purge(options: PurgeOptions, global_config: Option<&Path>) -> Result<()> {
    let config_path = match (options.config_file.as_deref(), global_config) {
        (Some(explicit), _) => absolute_path(explicit)?,
        (None, Some(global)) => absolute_path(global)?,
        (None, None) => match ConfigCascade::new(None)
            .resolve()
            .map_err(|error| CliError::failure(error.to_string()))?
            .path()
        {
            Some(path) => absolute_path(path)?,
            None => absolute_path(&default_config_path()?)?,
        },
    };
    let data_dir = absolute_path(&options.data_dir.clone().map_or_else(default_data_dir, Ok)?)?;
    let home = home_dir()?;
    if data_dir == Path::new("/") || home.starts_with(&data_dir) {
        return Err(CliError::usage(format!(
            "refusing to remove '{}': it contains the home directory",
            data_dir.display()
        )));
    }

    let mut files = Vec::new();
    match fs::symlink_metadata(&config_path) {
        Ok(metadata) if metadata.file_type().is_file() => files.push(config_path.clone()),
        Ok(_) => {
            return Err(CliError::failure(format!(
                "configuration '{}' is not a regular file; remove it by hand",
                config_path.display()
            )))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CliError::failure(format!(
                "cannot inspect configuration '{}': {error}",
                config_path.display()
            )))
        }
    }
    if let (Some(parent), Some(name)) = (config_path.parent(), config_path.file_name()) {
        let prefix = format!("{}.bak.", name.to_string_lossy());
        let generated = format!("{}.new", name.to_string_lossy());
        if let Ok(entries) = fs::read_dir(parent) {
            let mut backups = entries
                .filter_map(std::result::Result::ok)
                .filter(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    name.starts_with(&prefix) || name == generated
                })
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .map(|entry| entry.path())
                .collect::<Vec<_>>();
            backups.sort();
            files.extend(backups);
        }
    }
    let remove_data_dir = match fs::symlink_metadata(&data_dir) {
        Ok(metadata) if metadata.file_type().is_dir() => true,
        Ok(_) => {
            return Err(CliError::failure(format!(
                "data path '{}' is not a directory; remove it by hand",
                data_dir.display()
            )))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(CliError::failure(format!(
                "cannot inspect data directory '{}': {error}",
                data_dir.display()
            )))
        }
    };

    let outside = directories_outside(&config_path, &data_dir);
    if files.is_empty() && !remove_data_dir {
        println!("Nothing to remove.");
        return Ok(());
    }
    println!("The following will be removed permanently:");
    for file in &files {
        println!("  {}", file.display());
    }
    if remove_data_dir {
        println!("  {}/ (everything inside)", data_dir.display());
    }
    for directory in &outside {
        println!("Left in place (outside the data directory): {directory}");
    }
    if !options.yes {
        if !io::stdin().is_terminal() {
            return Err(CliError::usage(
                "confirmation needs a terminal; pass --yes to remove without asking",
            ));
        }
        if !matches!(
            prompt("Remove these? [y/N]: ")?
                .to_ascii_lowercase()
                .as_str(),
            "y" | "yes"
        ) {
            return Err(CliError::failure("nothing was removed"));
        }
    }

    for file in &files {
        fs::remove_file(file).map_err(|error| {
            CliError::failure(format!("cannot remove '{}': {error}", file.display()))
        })?;
    }
    if remove_data_dir {
        fs::remove_dir_all(&data_dir).map_err(|error| {
            CliError::failure(format!("cannot remove '{}': {error}", data_dir.display()))
        })?;
    }
    if let Some(parent) = config_path.parent() {
        // Only an emptied directory goes; anything else is not ours.
        let _ = fs::remove_dir(parent);
    }
    println!("Configuration and data removed.");
    Ok(())
}

/// Root directories the configuration names that lie outside `data_dir`.
fn directories_outside(config_path: &Path, data_dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(config_path) else {
        return Vec::new();
    };
    let Ok(Value::Mapping(mapping)) = serde_yaml::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let root = setting_in(&mapping, SettingKey::GlobalRoot)
        .and_then(Value::as_str)
        .map(PathBuf::from);
    SettingKey::ROOTS
        .into_iter()
        .filter_map(|key| setting_in(&mapping, key)?.as_str().map(PathBuf::from))
        .filter_map(|path| match &root {
            _ if path.is_absolute() => Some(path),
            Some(root) => absolute_path(&root.join(path)).ok(),
            // Relative to a root the file does not name: not ours to judge.
            None => None,
        })
        .filter(|path| !path.starts_with(data_dir))
        .map(|path| path.display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use narsor_model::domain::runtime_catalog::load_runtime;
    use narsor_protocol::controller::RuntimeKind;

    use super::*;

    const PATH: &str = "/etc/narsor/config.yaml";

    #[test]
    fn every_setting_is_written_or_listed_as_a_commented_default() {
        for setting in SettingKey::ALL {
            let commented = OPTIONAL_SETTINGS.iter().any(|(key, _, _)| *key == setting);
            let installer = INSTALLER_SETTINGS.iter().any(|(key, _)| *key == setting);
            assert!(
                commented != installer,
                "{setting}: add it to OPTIONAL_SETTINGS (or, if it must not be suggested, to \
                 INSTALLER_SETTINGS) so `narsor-cli init` writes every setting"
            );
        }
    }

    /// The file with the `# ` in front of every key removed, the way a user
    /// switches all defaults on.
    fn uncomment_all(text: &str) -> String {
        text.lines()
            .map(|line| {
                let content = line.trim_start();
                let indent = &line[..line.len() - content.len()];
                match content.strip_prefix("# ") {
                    Some(key_line) if is_key_line(key_line) => format!("{indent}{key_line}\n"),
                    _ => format!("{line}\n"),
                }
            })
            .collect()
    }

    fn is_key_line(text: &str) -> bool {
        text.split_once(':').is_some_and(|(key, rest)| {
            !key.is_empty()
                && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                && (rest.is_empty() || rest.starts_with(' '))
        })
    }

    #[test]
    fn local_install_keeps_the_layout_and_every_default_can_be_switched_on() {
        let mut config = Value::Mapping(Mapping::new());
        set_root_paths(&mut config, Path::new("/srv/narsor")).unwrap();
        let (text, written) = validate_config(Path::new(PATH), &config).unwrap();
        assert_eq!(
            written.get(SettingKey::GlobalRoot),
            Some(&SettingValue::Path(PathBuf::from("/srv/narsor")))
        );
        assert_eq!(
            written.get(SettingKey::CatalogDir),
            Some(&SettingValue::Path(PathBuf::from("catalog")))
        );
        assert!(written.get(SettingKey::AgentHarness).is_none());

        let lines: Vec<&str> = text.lines().collect();
        let home = lines
            .iter()
            .position(|line| line.trim_start() == "# home: host")
            .expect("local home listed");
        assert_eq!(
            lines[home - 1].trim_start(),
            "# Env: NARSOR_CONTROLLER__LOCAL__HOME"
        );
        for (setting, _, _) in OPTIONAL_SETTINGS {
            let env_line = format!("# Env: {}", setting.env_var());
            let count = lines
                .iter()
                .filter(|line| line.trim_start() == env_line)
                .count();
            assert_eq!(count, 1, "{setting}: {count} Env lines\n{text}");
        }
        assert!(!text.contains("Formerly"), "{text}");
        assert!(text.contains("#   claude:\n"), "{text}");
        assert!(!text.contains("{ claude:"), "{text}");

        let uncommented = uncomment_all(&text);
        for scope in [
            Scope::SERVER,
            Scope::WEB,
            Scope::TUI,
            Scope::CLI,
            Scope::RUNNER,
            Scope::CONTROLLER,
        ] {
            let parsed = config::file::parse(Path::new(PATH), &uncommented, &scope);
            assert!(
                parsed.is_ok(),
                "{scope:?}: {:?}\n{uncommented}",
                parsed.errors
            );
        }
        let all = config::file::parse(Path::new(PATH), &uncommented, &Scope::ALL)
            .into_result()
            .unwrap();
        for (setting, _, _) in OPTIONAL_SETTINGS {
            assert!(all.get(*setting).is_some(), "{setting} is not switched on");
        }
    }

    #[test]
    fn auth_login_can_save_the_server_in_the_file_init_writes() {
        let url = "https://a.example.com";
        let mut config = Value::Mapping(Mapping::new());
        set_root_paths(&mut config, Path::new("/srv/narsor")).unwrap();
        let text = validate_config(Path::new(PATH), &config).unwrap().0;

        // The commented template stays; the section is added below it.
        let edited = super::super::client_server::edit_config_text(&text, url).unwrap();
        assert!(edited.starts_with(&text));
        // The uncommented default (`server: ""`) is filled in, not doubled.
        let uncommented = uncomment_all(&text);
        let edited = super::super::client_server::edit_config_text(&uncommented, url).unwrap();
        assert_eq!(
            edited.matches("server: ").count(),
            uncommented.matches("server: ").count()
        );
    }

    #[test]
    fn server_role_writes_network_settings_uncommented() {
        let mut config = Value::Mapping(Mapping::new());
        set_root_paths(&mut config, Path::new("/srv/narsor")).unwrap();
        let parsed = validate_config(Path::new(PATH), &config).unwrap().1;
        let options = InitOptions {
            role: Some(InitRole::Server),
            non_interactive: true,
            server_bind: Some("10.0.0.5:8080".to_string()),
            oidc_issuer: Some("https://id.example.com".to_string()),
            oidc_audience: Some("narsor".to_string()),
            trusted_proxies: vec!["127.0.0.1".to_string(), "10.0.0.12".to_string()],
            ..InitOptions::default()
        };

        configure_server(&mut config, &parsed, &options, true).unwrap();
        let (text, written) = validate_config(Path::new(PATH), &config).unwrap();

        for setting in [
            SettingKey::ServerMode,
            SettingKey::ServerController,
            SettingKey::ServerBind,
            SettingKey::OidcIssuer,
            SettingKey::OidcAudience,
            SettingKey::TlsTermination,
            SettingKey::TrustedProxies,
        ] {
            assert!(written.get(setting).is_some(), "{setting} not written");
        }
        let lines: Vec<&str> = text.lines().collect();
        let issuer = lines
            .iter()
            .position(|line| line.trim_start().starts_with("issuer: "))
            .expect("issuer written");
        assert_eq!(
            lines[issuer - 1].trim_start(),
            "# Env: NARSOR_SERVER__OIDC__ISSUER",
            "{text}"
        );
        assert!(
            text.contains("    trusted_proxies:\n      - 127.0.0.1\n      - 10.0.0.12\n"),
            "{text}"
        );
        assert_eq!(
            written.get(SettingKey::TrustedProxies),
            Some(&SettingValue::Text("127.0.0.1,10.0.0.12".to_string()))
        );
    }

    #[test]
    fn written_lists_and_maps_use_block_yaml_and_keep_every_token() {
        let plain = [
            "--dangerously-skip-permissions",
            "--extra_param",
            "extra param value",
        ];
        let needs_quotes = ["key: value", "#not-a-comment", ""];
        for tokens in [&plain[..], &needs_quotes[..]] {
            let mut config = Mapping::new();
            let mut harnesses = Mapping::new();
            harnesses.insert(
                Value::String("claude".to_string()),
                Value::Sequence(
                    tokens
                        .iter()
                        .map(|t| Value::String(t.to_string()))
                        .collect(),
                ),
            );
            insert_setting(
                &mut config,
                SettingKey::AgentArgs,
                Value::Mapping(harnesses.clone()),
            );
            insert_setting(
                &mut config,
                SettingKey::LocalWorkspaceRoots,
                Value::Sequence(vec![]),
            );

            let (text, written) =
                validate_config(Path::new(PATH), &Value::Mapping(config)).unwrap();

            let reread: Value = serde_yaml::from_str(&text).unwrap();
            assert_eq!(
                reread["runner"]["agent_args"],
                Value::Mapping(harnesses),
                "{text}"
            );
            assert!(written.get(SettingKey::AgentArgs).is_some());
            assert!(text.contains("  local_workspace_roots: []\n"), "{text}");
            assert_eq!(
                written.get(SettingKey::LocalWorkspaceRoots),
                Some(&SettingValue::Text(String::new()))
            );
            if tokens == plain {
                assert!(
                    text.contains(
                        "  # Env: NARSOR_RUNNER__AGENT_ARGS\n  agent_args:\n    claude:\n      \
                         - --dangerously-skip-permissions\n      - --extra_param\n      \
                         - extra param value\n"
                    ),
                    "{text}"
                );
            }
        }
    }

    /// A scratch installation: the data and the configuration file under
    /// one temporary directory, removed on drop.
    struct Installation {
        root: PathBuf,
    }

    impl Installation {
        fn new(name: &str) -> Self {
            let root = env::temp_dir().join(format!("narsor-init-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn config(&self) -> PathBuf {
            self.root.join("config.yaml")
        }

        fn catalog(&self) -> PathBuf {
            self.root.join("data/catalog")
        }

        fn options(&self, role: InitRole, local_mode: Option<LocalWorkMode>) -> InitOptions {
            InitOptions {
                role: Some(role),
                non_interactive: true,
                data_dir: Some(self.root.join("data")),
                config_file: Some(self.config()),
                local_mode,
                ..InitOptions::default()
            }
        }

        /// Options of a non-interactive server installation with every
        /// required network setting.
        fn server_options(&self, insecure_process_mode: bool) -> InitOptions {
            InitOptions {
                server_bind: Some("10.0.0.5:8080".to_string()),
                oidc_issuer: Some("https://id.example.com".to_string()),
                oidc_audience: Some("narsor".to_string()),
                trusted_proxies: vec!["10.0.0.12".to_string()],
                insecure_process_mode,
                ..self.options(InitRole::Server, None)
            }
        }

        fn init(
            &self,
            role: InitRole,
            local_mode: Option<LocalWorkMode>,
            docker_check: DockerCheck<'_>,
        ) -> Result<()> {
            run_with(self.options(role, local_mode), None, docker_check)
        }

        fn written(&self, file: &Path, setting: SettingKey) -> Option<SettingValue> {
            let text = fs::read_to_string(file).unwrap();
            config::file::parse(file, &text, &Scope::ALL)
                .into_result()
                .unwrap()
                .get(setting)
                .cloned()
        }
    }

    impl Drop for Installation {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn docker_ready(_: ContainerEngine) -> std::result::Result<String, String> {
        Ok("27.0.1".to_string())
    }

    fn docker_missing(engine: ContainerEngine) -> std::result::Result<String, String> {
        Err(format!("{} not found", engine.as_str()))
    }

    fn docker_never_checked(_: ContainerEngine) -> std::result::Result<String, String> {
        panic!("Docker must not be checked")
    }

    fn only_podman_ready(engine: ContainerEngine) -> std::result::Result<String, String> {
        match engine {
            ContainerEngine::Podman => Ok("4.9.3".to_string()),
            ContainerEngine::Docker => Err("docker not found".to_string()),
        }
    }

    #[test]
    fn the_docker_mode_writes_the_engine_that_is_ready() {
        let text = |value: &str| Some(SettingValue::Text(value.to_string()));
        // (case, --docker-engine, engine check, engine written)
        let cases: [(
            &str,
            Option<DockerEngineArg>,
            fn(ContainerEngine) -> _,
            &str,
        ); 4] = [
            ("only podman", None, only_podman_ready, "podman"),
            ("both", None, docker_ready, "docker"),
            (
                "both, podman chosen",
                Some(DockerEngineArg::Podman),
                docker_ready,
                "podman",
            ),
            ("neither", None, docker_missing, "docker"),
        ];
        for (case, flag, check, engine) in cases {
            let install = Installation::new(&format!("engine-{}", case.replace([' ', ','], "-")));
            let options = InitOptions {
                docker_engine: flag,
                ..install.options(InitRole::Local, Some(LocalWorkMode::Docker))
            };

            run_with(options, None, &check).unwrap();

            let config = install.config();
            assert_eq!(
                install.written(&config, SettingKey::LocalMode),
                text("docker"),
                "{case}"
            );
            assert_eq!(
                install.written(&config, SettingKey::LocalEngine),
                text(engine),
                "{case}"
            );
        }
    }

    #[test]
    fn explicit_docker_mode_writes_the_setting_and_two_runtimes_the_controller_can_load() {
        for (case, check) in [
            ("ready", docker_ready as fn(ContainerEngine) -> _),
            ("unavailable", docker_missing),
        ] {
            let install = Installation::new(&format!("docker-{case}"));

            install
                .init(InitRole::Local, Some(LocalWorkMode::Docker), &check)
                .unwrap();

            assert_eq!(
                install.written(&install.config(), SettingKey::LocalMode),
                Some(SettingValue::Text("docker".to_string())),
                "{case}"
            );
            let text = fs::read_to_string(install.config()).unwrap();
            let all_on = uncomment_all(&text);
            config::file::parse(&install.config(), &all_on, &Scope::ALL)
                .into_result()
                .unwrap_or_else(|errors| panic!("{case}: {errors:?}\n{all_on}"));
            assert!(all_on.contains("home: private"), "{case}: {all_on}");

            let catalog = install.catalog();
            for (kind, expected) in [
                (RuntimeKind::Runner, &["base-tools", "claude-code"][..]),
                (RuntimeKind::Automation, &["base-tools"][..]),
            ] {
                let runtime = load_runtime(&catalog, kind)
                    .unwrap_or_else(|error| panic!("{case}, {kind}: {error}"));
                let names: Vec<&str> = runtime
                    .image
                    .components
                    .iter()
                    .map(|component| component.name.as_str())
                    .collect();
                assert_eq!(names, expected, "{case}, {kind}");
                let text = fs::read_to_string(
                    narsor_engine::persistence::paths::CatalogPaths::new(&catalog)
                        .runtime_file(kind),
                )
                .unwrap();
                assert!(text.contains("written by `narsor-cli init`"), "{text}");
            }
            assert!(
                catalog
                    .join("runtime/components/glab/component.yaml")
                    .is_file(),
                "{case}: the owner only adds the name"
            );
        }
    }

    #[test]
    fn rerun_keeps_the_configuration_and_an_existing_task_image() {
        let layout = narsor_engine::persistence::paths::CatalogPaths::new("/c");
        assert_eq!(runtime_dir(Path::new("/c")), layout.runtime_dir());
        for existing in ["runtime/runtime-runner.yaml", "runtime/runtime.yml"] {
            let install = Installation::new("rerun");
            // The catalogue the existing file names, not the default one.
            let catalog = install.root.join("elsewhere");
            let config = format!("server:\n  catalog: {}\n", catalog.display());
            fs::write(install.config(), &config).unwrap();
            let file = catalog.join(existing);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let custom = b"base: alpine:3\n";
            fs::write(&file, custom).unwrap();

            install
                .init(InitRole::Local, Some(LocalWorkMode::Docker), &docker_ready)
                .unwrap();

            assert_eq!(fs::read(&file).unwrap(), custom, "{existing}");
            let mut entries: Vec<_> = fs::read_dir(&catalog)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            entries.sort();
            let first = Path::new(existing).components().next().unwrap();
            assert_eq!(
                entries,
                [first.as_os_str()],
                "{existing}: nothing else written"
            );
            assert!(!install.catalog().exists(), "{existing}: default catalogue");
            assert_eq!(fs::read_to_string(install.config()).unwrap(), config);
            assert_eq!(
                install.written(&install.root.join("config.yaml.new"), SettingKey::LocalMode),
                Some(SettingValue::Text("docker".to_string()))
            );
        }
    }

    #[test]
    fn rerun_defaults_to_the_work_mode_of_the_existing_configuration() {
        let docker = Some(SettingValue::Text("docker".to_string()));
        for (flag, written) in [(None, docker), (Some(LocalWorkMode::Process), None)] {
            let install = Installation::new("existing-mode");
            let catalog = install.root.join("elsewhere");
            fs::write(
                install.config(),
                format!(
                    "server:\n  catalog: {}\ncontroller:\n  local:\n    mode: docker\n",
                    catalog.display()
                ),
            )
            .unwrap();

            install.init(InitRole::Local, flag, &docker_ready).unwrap();

            assert_eq!(
                install.written(&install.root.join("config.yaml.new"), SettingKey::LocalMode),
                written,
                "{flag:?}"
            );
            assert_eq!(
                catalog.join("runtime/runtime-runner.yaml").is_file(),
                flag.is_none(),
                "{flag:?}"
            );
            assert!(!install.catalog().exists(), "{flag:?}: default catalogue");
        }
    }

    #[test]
    fn without_a_chosen_mode_tasks_stay_on_the_host() {
        let install = Installation::new("process");

        install
            .init(InitRole::Local, None, &docker_never_checked)
            .unwrap();

        assert_eq!(
            install.written(&install.config(), SettingKey::LocalMode),
            None
        );
        assert!(!install.catalog().exists());
    }

    #[test]
    fn server_role_starts_its_own_controller_in_docker_unless_the_process_risk_is_accepted() {
        let text = |value: &str| Some(SettingValue::Text(value.to_string()));
        for (insecure, check, mode, consent) in [
            (
                false,
                docker_ready as fn(ContainerEngine) -> _,
                "docker",
                None,
            ),
            (true, docker_never_checked, "process", text("true")),
        ] {
            let install = Installation::new(&format!("server-{mode}"));

            run_with(install.server_options(insecure), None, &check).unwrap();

            let config = install.config();
            assert_eq!(
                install.written(&config, SettingKey::ServerController),
                text("local")
            );
            assert_eq!(
                install.written(&config, SettingKey::LocalMode),
                text(mode),
                "{mode}"
            );
            assert_eq!(
                install.written(&config, SettingKey::LocalInsecureProcessMode),
                consent,
                "{mode}"
            );
            if insecure {
                let written = fs::read_to_string(&config).unwrap();
                assert!(written.contains(PROCESS_MODE_RISK), "{written}");
            }
            assert!(!install.catalog().join("backends").exists(), "{mode}");
        }
    }

    #[test]
    fn work_mode_options_outside_their_role_are_refused() {
        for (role, mode, insecure, expected) in [
            (
                InitRole::Frontend,
                Some(LocalWorkMode::Docker),
                false,
                "--local-mode",
            ),
            (
                InitRole::Server,
                Some(LocalWorkMode::Process),
                false,
                "--insecure-process-mode",
            ),
            (
                InitRole::Server,
                Some(LocalWorkMode::Docker),
                true,
                "--insecure-process-mode",
            ),
            (InitRole::Local, None, true, "--insecure-process-mode"),
        ] {
            let install = Installation::new(&format!("refused-{}", role_name(role)));
            let options = InitOptions {
                insecure_process_mode: insecure,
                ..install.server_options(false)
            };
            let options = InitOptions {
                role: Some(role),
                local_mode: mode,
                ..options
            };

            let error = run_with(options, None, &docker_never_checked).unwrap_err();

            assert!(error.message.contains(expected), "{}", error.message);
            assert!(!install.config().exists());
        }
    }
}
