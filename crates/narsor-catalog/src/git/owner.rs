//! `git` with the owner's own access, on the owner's computer, for a
//! repository whose content is not trusted yet.
//!
//! What is the owner's stays: their configuration with its credential
//! helpers, proxies and `url.*.insteadOf` rewrites, their SSH setup and
//! agent. What is not needed to reach the git host is switched off:
//!
//! | Part | How |
//! | --- | --- |
//! | hooks, also those that the configuration defines (`hook.<name>.command`) | `core.hooksPath`, and `enabled = false` for each name |
//! | other programs beside the fetch: file system monitor, maintenance | off |
//! | submodules | not fetched |
//! | transports | `https` and `ssh` only (`GIT_ALLOW_PROTOCOL`) |
//! | HTTP redirects | not followed, as with pinned access |
//!
//! Git compares the transport limit with the address that it really uses, so
//! it also holds after a rewrite by `url.*.insteadOf`. A redirect is another
//! matter than a rewrite: the git host decides it, not the owner. It could
//! send a header of `http.extraHeader` to another host, or make a credential
//! helper answer for one.
//!
//! With [`Prompts::Never`] nothing asks: no terminal prompt, no askpass
//! program, no dialog of a credential helper that git can switch off, SSH in
//! batch mode, and no controlling terminal, so that a program that ignores
//! all of this has nothing to ask on. A program that shows a window by itself
//! (an agent that wants a confirmation) is ended by the time limit.
//!
//! A checkout does not belong here: it needs no access, so it runs without
//! the owner's configuration, and no filter of theirs is defined for it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use narsor_shared::cancel::CancelToken;
use narsor_shared::process_group::end_with_this_thread;

use super::bounded_run::{run_attended, run_detached, Finished, Stopped};
use super::git_ssh::host_key_problem;

/// The variables that name a repository for git. A client can run inside a
/// hook or an alias of git, and its git must not work on that repository.
/// `GIT_CONFIG` would replace the files that `git config` reads.
pub const REPOSITORY_ENVS: [&str; 11] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_SHALLOW_FILE",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_TEMPLATE_DIR",
    "GIT_CONFIG",
];

/// The settings that replace the owner's for a fetch.
const FIXED_SETTINGS: [&str; 6] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "fetch.recurseSubmodules=false",
    "gc.auto=0",
    "maintenance.auto=false",
    "http.followRedirects=false",
];

/// The variable with the value of every setting that is switched off by its
/// name. `--config-env` splits at the last `=`, so a name with a `=` in it
/// cannot escape, as it would with `-c`.
const FALSE_ENV: &str = "NARSOR_GIT_FALSE";

/// The time limit of a command that only reads the owner's setup.
const SETUP_LIMIT: Duration = Duration::from_secs(60);

/// Whether git and its helpers may ask the person at the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompts {
    /// Never: a check in the background.
    Never,
    /// As the owner's git does it: a check that a person started in a
    /// terminal and waits for.
    Ask,
}

/// The owner's git, for one folder.
#[derive(Debug)]
pub struct OwnerGit {
    dir: PathBuf,
    prompts: Prompts,
    /// Stops every run.
    cancel: CancelToken,
    /// The settings of the owner that would win over [`FIXED_SETTINGS`],
    /// because they are for one URL or one hook.
    switched_off: Vec<String>,
    /// The owner's SSH command in batch mode; `None` leaves it as it is.
    ssh_command: Option<String>,
}

impl OwnerGit {
    /// Reads the owner's setup as it applies in the repository `dir`. The
    /// error says why git could not read it.
    pub fn read(dir: &Path, prompts: Prompts) -> Result<Self, String> {
        Self::read_until(dir, prompts, CancelToken::default())
    }

    /// [`Self::read`], where `cancel` stops this and every later run.
    pub fn read_until(dir: &Path, prompts: Prompts, cancel: CancelToken) -> Result<Self, String> {
        let mut command = base_command(dir, prompts);
        command.args(["config", "--null", "--list"]);
        let listed =
            run_detached(command, SETUP_LIMIT, &cancel).map_err(|stopped| match stopped {
                Stopped::Spawn(error) => format!("could not run git: {error}"),
                Stopped::Wait(error) => format!("could not wait for git: {error}"),
                Stopped::Cancelled => "git config was cancelled".to_string(),
                Stopped::TimedOut => "git config did not end and was stopped".to_string(),
            })?;
        if !listed.success || listed.stdout_cut {
            return Err(format!(
                "your git configuration could not be read: {}",
                listed.failure_text(Some("config"))
            ));
        }
        // `<key>\n<value>`, or only the key when it has no value.
        let settings: Vec<(&str, &str)> = listed
            .stdout
            .split_terminator('\0')
            .map(|setting| setting.split_once('\n').unwrap_or((setting, "")))
            .collect();
        let mut switched_off: Vec<String> = settings
            .iter()
            .filter_map(|(key, _)| overriding_setting(key, prompts))
            .collect();
        switched_off.sort();
        switched_off.dedup();
        let last = |wanted: &str| {
            settings
                .iter()
                .rev()
                .find(|(key, _)| *key == wanted)
                .map(|(_, value)| value.to_string())
        };
        let ssh_command = match prompts {
            Prompts::Ask => None,
            Prompts::Never => {
                batch_ssh_command(dir, last("core.sshcommand"), last("ssh.variant"), &cancel)
            }
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            prompts,
            cancel,
            switched_off,
            ssh_command,
        })
    }

    /// `git <args>` in the folder, with the owner's access and the limits of
    /// this module.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = base_command(&self.dir, self.prompts);
        for setting in FIXED_SETTINGS {
            command.args(["-c", setting]);
        }
        if self.prompts == Prompts::Never {
            command.args(["-c", "credential.interactive=false"]);
        }
        for key in &self.switched_off {
            command.arg(format!("--config-env={key}={FALSE_ENV}"));
        }
        command
            .args(args)
            .env(FALSE_ENV, "false")
            .env("GIT_ALLOW_PROTOCOL", "https:ssh");
        if let Some(line) = &self.ssh_command {
            command.env("GIT_SSH_COMMAND", line);
        }
        command
    }

    /// Runs [`Self::command`]. In the background it ends after `limit` with
    /// all its processes. With [`Prompts::Ask`] there is no limit: a person
    /// answers in their own time, and stops it with Ctrl-C.
    ///
    /// Git ends with the thread that calls this: a killed client could not
    /// hold it to the limit any more.
    pub fn run(&self, args: &[&str], limit: Duration) -> Result<Finished, Stopped> {
        let mut command = self.command(args);
        end_with_this_thread(&mut command);
        match self.prompts {
            Prompts::Never => run_detached(command, limit, &self.cancel),
            Prompts::Ask => run_attended(command, &self.cancel),
        }
    }
}

/// Whether git or `ssh` failed because it could not ask for something: a
/// user name, a password, a passphrase or an unknown host key. A changed host
/// key is no such case, because no answer accepts it.
pub fn needed_an_answer(stderr: &str) -> bool {
    const SIGNS: [&str; 6] = [
        "could not read Username for ",
        "could not read Password for ",
        "terminal prompts disabled",
        // With `credential.interactive=false`.
        "unable to get password from user",
        "Host key verification failed",
        "Permission denied (",
    ];
    host_key_problem(stderr).is_none() && SIGNS.iter().any(|sign| stderr.contains(sign))
}

fn base_command(dir: &Path, prompts: Prompts) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    apply_environment(&mut command, prompts);
    command
}

fn apply_environment(command: &mut Command, prompts: Prompts) {
    for name in REPOSITORY_ENVS {
        command.env_remove(name);
    }
    // English messages, which `needed_an_answer` reads.
    command.env("LC_ALL", "C");
    if prompts == Prompts::Never {
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            // Set and empty: git then looks at no other askpass setting.
            .env("GIT_ASKPASS", "")
            .env_remove("SSH_ASKPASS")
            .env("SSH_ASKPASS_REQUIRE", "never")
            // Git Credential Manager prefers its variable to the setting.
            .env("GCM_INTERACTIVE", "never");
    }
}

/// The setting to switch off because of the owner's setting `key`, as `git
/// config --list` writes it: section and name in lower case.
fn overriding_setting(key: &str, prompts: Prompts) -> Option<String> {
    let (section, rest) = key.split_once('.')?;
    let (subsection, name) = rest.rsplit_once('.')?;
    match (section, name) {
        ("hook", _) => Some(format!("hook.{subsection}.enabled")),
        ("http", "followredirects") => Some(key.to_string()),
        ("credential", "interactive") if prompts == Prompts::Never => Some(key.to_string()),
        _ => None,
    }
}

/// The SSH command that git would use, with the option for batch mode added.
/// `None` when it takes no such option: it then runs as the owner has it, and
/// without a terminal it cannot ask either.
fn batch_ssh_command(
    dir: &Path,
    configured: Option<String>,
    configured_variant: Option<String>,
    cancel: &CancelToken,
) -> Option<String> {
    // The order of git: `GIT_SSH_COMMAND`, `core.sshCommand`, `GIT_SSH`, ssh.
    let line = if let Some(line) = non_empty_env("GIT_SSH_COMMAND") {
        line.into_string().ok()?
    } else if let Some(line) = configured.filter(|line| !line.trim().is_empty()) {
        line
    } else if let Some(program) = non_empty_env("GIT_SSH") {
        // The path of a program, not a line for the shell.
        format!("'{}'", program.into_string().ok()?.replace('\'', r"'\''"))
    } else {
        "ssh".to_string()
    };
    let line = line.trim_end();
    let variant = match std::env::var_os("GIT_SSH_VARIANT") {
        Some(variant) => Some(variant.to_string_lossy().into_owned()),
        None => configured_variant,
    };
    let option = match variant.as_deref() {
        None | Some("auto") => detected_batch_option(dir, line, cancel)?,
        Some("plink" | "putty") => PLINK_BATCH,
        // Git itself runs TortoisePlink in batch mode, and `simple` takes
        // only a host and a command.
        Some("tortoiseplink" | "simple") => return None,
        Some(_) => OPENSSH_BATCH,
    };
    Some(format!("{line} {option}"))
}

const OPENSSH_BATCH: &str = "-o BatchMode=yes";
const PLINK_BATCH: &str = "-batch";

/// The batch option of the program in `line`, found as git finds the kind of
/// program: by its name, else by a run with `-G`, which only OpenSSH knows
/// and which connects to nothing.
fn detected_batch_option(dir: &Path, line: &str, cancel: &CancelToken) -> Option<&'static str> {
    let program = first_word(line).to_ascii_lowercase();
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    match name.strip_suffix(".exe").unwrap_or(name) {
        "ssh" => return Some(OPENSSH_BATCH),
        "plink" => return Some(PLINK_BATCH),
        "tortoiseplink" => return None,
        _ => {}
    }
    let mut probe = Command::new("sh");
    probe
        .arg("-c")
        .arg(format!("{line} -G {OPENSSH_BATCH} \"$@\""))
        .args(["ssh", "localhost"])
        .current_dir(dir);
    apply_environment(&mut probe, Prompts::Never);
    run_detached(probe, SETUP_LIMIT, cancel)
        .is_ok_and(|finished| finished.success)
        .then_some(OPENSSH_BATCH)
}

fn first_word(line: &str) -> &str {
    let line = line.trim_start();
    match line.chars().next() {
        Some(quote @ ('\'' | '"')) => line[1..].split(quote).next().unwrap_or_default(),
        _ => line.split_whitespace().next().unwrap_or_default(),
    }
}

fn non_empty_env(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}
