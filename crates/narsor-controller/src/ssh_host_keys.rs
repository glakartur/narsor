//! The SSH host keys a controller records for its tasks' repositories, where
//! Narsor owns them: Docker and Kubernetes tasks, and the process-mode tasks
//! of a local controller that serves a control plane on another machine.
//!
//! | Controller | Store | Forget command |
//! | --- | --- | --- |
//! | local | `{state_root}/narsor-controller-local/ssh/known_hosts` | `narsor-cli ssh-host-key forget <host>` |
//! | Kubernetes | `ssh/known_hosts` beside the controller credential, on its state PVC | `narsor-controller kubernetes ssh-host-key forget <host>` (in the controller Pod) |
//!
//! Before a launch ([`SshHostKeys::record_missing`]) the controller scans
//! every SSH host of the task's repositories that has no recorded key
//! (`ssh-keyscan`) and appends what it found. A scan runs on its own thread,
//! never in the controller step: the launch waits until it ends and is
//! tried again (one scan per host at a time, however many tasks wait for
//! it). The controller is the only
//! writer of its store; a task never changes it. The runner gets only the
//! lines of its task's hosts and the forget command text
//! ([`SshHostKeys::runner_args`]), writes them to a private file and
//! connects with strict host key checking: a host nobody scanned fails
//! closed.
//!
//! A scan that fails (a host that does not answer) makes the launch wait
//! with the reason: nothing is created and the task is not lost. The host
//! is scanned again only after [`RETRY_AFTER`]. A controller without
//! `ssh-keyscan` refuses the task: it needs OpenSSH installed.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use narsor_controller_runtime::backend::PreLaunch;
use narsor_model::domain::TaskLaunchSpec;
use narsor_shared::git::known_hosts::{self, host_pattern};
use narsor_shared::git::{check_git_remote, RemoteKind, RemoteWording};

/// How long `ssh-keyscan` waits for a host, in seconds.
pub const SCAN_TIMEOUT_SECS: u32 = 10;

/// How long a host whose scan failed is not scanned again.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);

/// The runner flag that carries one recorded known-hosts line.
pub const KNOWN_HOST_FLAG: &str = "--ssh-known-host";

/// The runner flag that carries the forget command text.
pub const FORGET_COMMAND_FLAG: &str = "--ssh-forget-command";

/// Why a scan found no key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// `ssh-keyscan` is not installed.
    NoScanner,
    /// The host gave no key: it does not answer, or it is no SSH server.
    Failed(String),
}

/// What reads the host keys of a host: `ssh-keyscan` in production, a
/// fake in tests.
pub trait HostKeyScanner: Send + Sync + fmt::Debug {
    /// The known-hosts lines of `host` on `port`.
    fn scan(&self, host: &str, port: u16) -> Result<Vec<String>, ScanError>;
}

/// `ssh-keyscan -T <timeout> -p <port> -- <host>`.
#[derive(Debug, Clone)]
pub struct Keyscan {
    program: PathBuf,
}

impl Default for Keyscan {
    fn default() -> Self {
        Self {
            program: PathBuf::from("ssh-keyscan"),
        }
    }
}

impl HostKeyScanner for Keyscan {
    fn scan(&self, host: &str, port: u16) -> Result<Vec<String>, ScanError> {
        let mut command = Command::new(&self.program);
        command.args([
            "-T",
            &SCAN_TIMEOUT_SECS.to_string(),
            "-p",
            &port.to_string(),
            "--",
            host,
        ]);
        let output = run_limited(command, SCAN_HARD_LIMIT).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => ScanError::NoScanner,
            io::ErrorKind::TimedOut => ScanError::Failed(format!(
                "ssh-keyscan gave no answer within {} s",
                SCAN_HARD_LIMIT.as_secs()
            )),
            _ => ScanError::Failed(format!("cannot run ssh-keyscan: {error}")),
        })?;
        let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect();
        if lines.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let reason = stderr
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .unwrap_or("it gave no host key");
            return Err(ScanError::Failed(reason.to_string()));
        }
        Ok(lines)
    }
}

/// The hard wall-clock limit of one `ssh-keyscan`: `-T` bounds each read,
/// not the whole scan.
const SCAN_HARD_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The most output of one scan that is kept: a host's keys are a few lines.
const SCAN_OUTPUT_LIMIT: u64 = 64 * 1024;

/// Runs `command` with no stdin, keeps at most [`SCAN_OUTPUT_LIMIT`] bytes
/// of each output, and kills it after `limit` (an error of kind
/// `TimedOut`).
fn run_limited(
    mut command: Command,
    limit: std::time::Duration,
) -> io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            if let Some(pipe) = pipe {
                let mut pipe = pipe;
                let _ = (&mut pipe).take(SCAN_OUTPUT_LIMIT).read_to_end(&mut kept);
                // Drain the rest so the child never blocks on a full pipe.
                let _ = io::copy(&mut pipe, &mut io::sink());
            }
            kept
        })
    };
    let stdout = read(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = read(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the scan took too long",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// One controller's host key store and how it fills it.
#[derive(Debug, Clone)]
pub struct SshHostKeys {
    file: PathBuf,
    forget_command: String,
    scanner: Arc<dyn HostKeyScanner>,
    /// One append at a time in this process; the file lock ([`locked`])
    /// keeps a forget command of another process apart.
    turn: Arc<Mutex<()>>,
    /// The scans that run or failed, by host and port. A host without an
    /// entry and without a recorded key is scanned at the next launch.
    scans: Arc<Mutex<HashMap<(String, u16), Scan>>>,
    retry_after: Duration,
}

/// The state of the scan of one host.
#[derive(Debug, Clone)]
enum Scan {
    Running,
    Failed { error: ScanError, retry_at: Instant },
}

impl SshHostKeys {
    /// The store `file`, filled with `ssh-keyscan`; `forget_command` is what
    /// a person runs, followed by the host, to forget a recorded key.
    pub fn new(file: impl Into<PathBuf>, forget_command: impl Into<String>) -> Self {
        Self::with_scanner(file, forget_command, Arc::new(Keyscan::default()))
    }

    /// [`Self::new`] with another scanner.
    pub fn with_scanner(
        file: impl Into<PathBuf>,
        forget_command: impl Into<String>,
        scanner: Arc<dyn HostKeyScanner>,
    ) -> Self {
        Self {
            file: file.into(),
            forget_command: forget_command.into(),
            scanner,
            turn: Arc::new(Mutex::new(())),
            scans: Arc::new(Mutex::new(HashMap::new())),
            retry_after: RETRY_AFTER,
        }
    }

    /// This store with another wait after a failed scan than [`RETRY_AFTER`].
    #[cfg(test)]
    pub(crate) fn with_retry_after(mut self, retry_after: Duration) -> Self {
        self.retry_after = retry_after;
        self
    }

    /// The store file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// [`PreLaunch::Proceed`] once every SSH host of `spec` has a recorded
    /// key. For a host without one it starts a scan on its own thread (none
    /// while one runs or while a failed one waits [`RETRY_AFTER`]) and
    /// gives [`PreLaunch::Wait`] naming the host; [`PreLaunch::Refuse`]
    /// without `ssh-keyscan`. Never waits on the network: it only reads the
    /// store file.
    pub fn record_missing(&self, spec: &TaskLaunchSpec) -> PreLaunch {
        let mut outcome = PreLaunch::Proceed;
        for (host, port) in ssh_hosts(spec) {
            let host_outcome = self.record_host(host, port);
            outcome = match (outcome, host_outcome) {
                (refused @ PreLaunch::Refuse { .. }, _) => refused,
                (_, refused @ PreLaunch::Refuse { .. }) => refused,
                (PreLaunch::Proceed, other) => other,
                (waiting, _) => waiting,
            };
        }
        outcome
    }

    fn record_host(&self, host: String, port: u16) -> PreLaunch {
        let place = host_pattern(&host, port);
        // The scan state and the store are read under one lock: a scan that
        // ended appended its key before it gave up its entry.
        let mut scans = self.scans.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (host, port);
        match scans.get(&key) {
            Some(Scan::Running) => {
                return PreLaunch::Wait {
                    detail: format!(
                        "recording the SSH host key of {place}; the launch is tried again"
                    ),
                }
            }
            Some(Scan::Failed { error, retry_at }) if Instant::now() < *retry_at => {
                return match error {
                    ScanError::NoScanner => no_scanner(&place),
                    ScanError::Failed(reason) => PreLaunch::Wait {
                        detail: waiting_for(&place, reason),
                    },
                }
            }
            _ => {}
        }
        match known_hosts::lines_for_host(&self.file, &key.0, key.1) {
            Ok(lines) if !lines.is_empty() => return PreLaunch::Proceed,
            Ok(_) => {}
            Err(error) => {
                return PreLaunch::Wait {
                    detail: format!(
                        "cannot read the recorded SSH host keys ({}): {error}",
                        self.file.display()
                    ),
                }
            }
        }
        scans.insert(key.clone(), Scan::Running);
        let keys = self.clone();
        let (host, port) = key.clone();
        let started = std::thread::Builder::new()
            .name("ssh-keyscan".to_string())
            .spawn(move || keys.scan_host(host, port));
        if let Err(error) = started {
            scans.remove(&key);
            return PreLaunch::Wait {
                detail: waiting_for(&place, &format!("cannot start the scan: {error}")),
            };
        }
        PreLaunch::Wait {
            detail: format!("recording the SSH host key of {place}; the launch is tried again"),
        }
    }

    /// Scans `host` and appends its keys, then ends its entry: removed
    /// when the key is recorded, a failure to wait out otherwise.
    fn scan_host(&self, host: String, port: u16) {
        let place = host_pattern(&host, port);
        let recorded = self
            .scanner
            .scan(&host, port)
            .and_then(|lines| {
                let lines: Vec<String> = lines
                    .into_iter()
                    .map(|line| line.trim().to_string())
                    .filter(|line| known_hosts::line_names(line, &host, port))
                    .collect();
                if lines.is_empty() {
                    return Err(ScanError::Failed("it gave no host key".to_string()));
                }
                Ok(lines)
            })
            .and_then(|lines| {
                // The scan ran without the lock (it waits on the network);
                // check again under it, so a host is never recorded twice.
                let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
                locked(&self.file, || {
                    if known_hosts::lines_for_host(&self.file, &host, port)?.is_empty() {
                        known_hosts::append_lines(&self.file, &lines)?;
                    }
                    Ok(())
                })
                .map_err(|error| {
                    ScanError::Failed(format!(
                        "cannot record it in {}: {error}",
                        self.file.display()
                    ))
                })
            });
        let mut scans = self.scans.lock().unwrap_or_else(PoisonError::into_inner);
        match recorded {
            Ok(()) => {
                scans.remove(&(host, port));
                tracing::info!(host = %place, "controller: recorded the SSH host key of a repository host");
            }
            Err(error) => {
                tracing::warn!(host = %place, ?error, "controller: cannot record the SSH host key of a repository host");
                scans.insert(
                    (host, port),
                    Scan::Failed {
                        error,
                        retry_at: Instant::now() + self.retry_after,
                    },
                );
            }
        }
    }

    /// The runner arguments for `spec`: the forget command text, and the
    /// recorded lines of the task's SSH hosts only. Always given, also
    /// without an SSH host, so the runner checks every host strictly.
    pub fn runner_args(&self, spec: &TaskLaunchSpec) -> io::Result<Vec<String>> {
        let mut args = vec![FORGET_COMMAND_FLAG.to_string(), self.forget_command.clone()];
        for (host, port) in ssh_hosts(spec) {
            for line in known_hosts::lines_for_host(&self.file, &host, port)? {
                args.push(KNOWN_HOST_FLAG.to_string());
                args.push(line);
            }
        }
        Ok(args)
    }

    /// Forgets every recorded key of `named` (`host`, or `[host]:port` for
    /// another port than 22), so the next launch records the key the host
    /// has now. Returns the host as `ssh` names it, and whether a key was
    /// recorded.
    pub fn forget(&self, named: &str) -> Result<(String, bool), ForgetError> {
        forget(&self.file, named)
    }
}

/// Forgets the recorded keys of `named` in the store `file`; see
/// [`SshHostKeys::forget`].
pub fn forget(file: &Path, named: &str) -> Result<(String, bool), ForgetError> {
    let (host, port) = known_hosts::parse_host(named).ok_or_else(|| {
        ForgetError::InvalidHost(format!(
            "'{}' is not a host name: give 'host' or '[host]:port'",
            named.escape_debug()
        ))
    })?;
    let forgotten = locked(file, || known_hosts::remove_host(file, &host, port))
        .map_err(|error| ForgetError::Store(format!("{}: {error}", file.display())))?;
    Ok((host_pattern(&host, port), forgotten))
}

/// Why a forget command failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgetError {
    /// The text is not a host name.
    InvalidHost(String),
    /// The store could not be read or written.
    Store(String),
}

impl fmt::Display for ForgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHost(reason) => f.write_str(reason),
            Self::Store(reason) => write!(f, "cannot change the recorded SSH host keys: {reason}"),
        }
    }
}

fn no_scanner(place: &str) -> PreLaunch {
    PreLaunch::Refuse {
        reason: format!(
            "the repository host {place} is reached over SSH, and this controller cannot \
             record its host key: ssh-keyscan is missing; install OpenSSH on the \
             controller's computer or image"
        ),
    }
}

fn waiting_for(place: &str, reason: &str) -> String {
    format!("waiting to record the SSH host key of {place}: {reason}; the launch is tried again")
}

/// The SSH hosts of `spec`'s repositories, each once. A remote the shared
/// policy refuses has none: the launch checks and the runner refuse it.
fn ssh_hosts(spec: &TaskLaunchSpec) -> BTreeSet<(String, u16)> {
    spec.workspace
        .git_identities()
        .filter_map(|identity| {
            match check_git_remote(&identity.remote_url, &RemoteWording::TASK_REPOSITORY) {
                Ok(RemoteKind::Ssh { host, port }) => Some((host, port)),
                _ => None,
            }
        })
        .collect()
}

/// Runs `change` while holding an exclusive lock on `{file}.lock`, so the
/// controller and a forget command never write over each other's change.
fn locked<T>(file: &Path, change: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    if let Some(parent) = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let mut name = file.as_os_str().to_owned();
    name.push(".lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(PathBuf::from(name))?;
    // SAFETY: `flock` on a descriptor this function owns; the kernel drops
    // the lock when the file is closed, at the end of this function.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    change()
}

#[cfg(test)]
mod tests {
    use super::*;
    use narsor_model::domain::{
        GitIdentity, ResolvedEnvironment, ResourceProfile, TaskRepository, TaskRepositorySource,
        TaskWorkspace,
    };

    /// A scanner that answers from a table and counts its calls; with a
    /// gate it answers only once the gate is opened.
    #[derive(Debug, Default)]
    struct FakeScanner {
        calls: Mutex<Vec<(String, u16)>>,
        missing: bool,
        gate: Option<(Mutex<bool>, std::sync::Condvar)>,
    }

    impl HostKeyScanner for FakeScanner {
        fn scan(&self, host: &str, port: u16) -> Result<Vec<String>, ScanError> {
            self.calls.lock().unwrap().push((host.to_string(), port));
            if let Some((open, opened)) = &self.gate {
                let mut open = open.lock().unwrap();
                while !*open {
                    open = opened.wait(open).unwrap();
                }
            }
            if self.missing {
                return Err(ScanError::NoScanner);
            }
            match host {
                "down.example" => Err(ScanError::Failed("Connection refused".to_string())),
                _ => Ok(vec![
                    "# a comment ssh-keyscan prints".to_string(),
                    format!("{} ssh-ed25519 AAAAkey-of-{host}", host_pattern(host, port)),
                ]),
            }
        }
    }

    impl FakeScanner {
        fn calls(&self) -> Vec<(String, u16)> {
            self.calls.lock().unwrap().clone()
        }

        fn gated() -> Self {
            Self {
                gate: Some((Mutex::new(false), std::sync::Condvar::new())),
                ..Self::default()
            }
        }

        fn open(&self) {
            let (open, opened) = self.gate.as_ref().unwrap();
            *open.lock().unwrap() = true;
            opened.notify_all();
        }
    }

    /// What `record_missing` gives once no scan of `task` runs any more.
    fn settled(keys: &SshHostKeys, task: &TaskLaunchSpec) -> PreLaunch {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let outcome = keys.record_missing(task);
            let running =
                matches!(&outcome, PreLaunch::Wait { detail } if detail.starts_with("recording"));
            if !running || Instant::now() > deadline {
                return outcome;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn spec(remotes: &[&str]) -> TaskLaunchSpec {
        let repositories = remotes
            .iter()
            .enumerate()
            .map(|(index, remote)| {
                TaskRepository::new(
                    format!("r{index}"),
                    TaskRepositorySource::Git(Box::new(GitIdentity {
                        repository: None,
                        remote_url: remote.to_string(),
                        commit: String::new(),
                        git_ref: None,
                        ref_origin: None,
                        credential: None,
                    })),
                )
            })
            .collect();
        TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({}),
            TaskWorkspace { repositories },
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        )
    }

    struct Store {
        dir: PathBuf,
        scanner: Arc<FakeScanner>,
        keys: SshHostKeys,
    }

    impl Store {
        fn new(scanner: FakeScanner) -> Self {
            let dir =
                std::env::temp_dir().join(format!("narsor-ssh-keys-{}", uuid::Uuid::new_v4()));
            let scanner = Arc::new(scanner);
            let keys = SshHostKeys::with_scanner(
                dir.join("ssh").join("known_hosts"),
                "narsor-cli ssh-host-key forget",
                scanner.clone(),
            );
            Self { dir, scanner, keys }
        }

        fn lines(&self) -> Vec<String> {
            known_hosts::read_lines(self.keys.file()).unwrap()
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_scan_that_never_ends_is_killed_at_the_hard_limit() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 5"]);
        let started = std::time::Instant::now();

        let error = run_limited(command, std::time::Duration::from_millis(200)).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn a_missing_host_is_scanned_once_and_the_runner_gets_only_its_tasks_hosts() {
        let store = Store::new(FakeScanner::default());
        known_hosts::append_lines(
            store.keys.file(),
            &[
                "known.example ssh-ed25519 AAAAknown".to_string(),
                "other.example ssh-ed25519 AAAAother".to_string(),
            ],
        )
        .unwrap();
        let task = spec(&[
            "git@known.example:team/a.git",
            "ssh://git@new.example:2222/team/b.git",
            "https://forge.example/team/c.git",
        ]);

        assert!(matches!(
            store.keys.record_missing(&task),
            PreLaunch::Wait { .. }
        ));
        assert_eq!(settled(&store.keys, &task), PreLaunch::Proceed);
        assert_eq!(store.keys.record_missing(&task), PreLaunch::Proceed);

        assert_eq!(
            store.scanner.calls(),
            vec![("new.example".to_string(), 2222)],
            "only the host without a key, and only once"
        );
        let args = store.keys.runner_args(&task).unwrap();
        assert_eq!(
            args,
            [
                FORGET_COMMAND_FLAG,
                "narsor-cli ssh-host-key forget",
                KNOWN_HOST_FLAG,
                "known.example ssh-ed25519 AAAAknown",
                KNOWN_HOST_FLAG,
                "[new.example]:2222 ssh-ed25519 AAAAkey-of-new.example",
            ]
        );
        assert!(store.lines().iter().all(|line| !line.starts_with('#')));
    }

    #[test]
    fn a_task_without_an_ssh_remote_scans_nothing_and_gets_no_host_key() {
        let store = Store::new(FakeScanner::default());
        let task = spec(&["https://forge.example/team/c.git"]);

        assert_eq!(store.keys.record_missing(&task), PreLaunch::Proceed);
        assert!(store.scanner.calls().is_empty());
        assert_eq!(
            store.keys.runner_args(&task).unwrap(),
            [FORGET_COMMAND_FLAG, "narsor-cli ssh-host-key forget"]
        );
    }

    #[test]
    fn a_failed_scan_waits_naming_the_host_and_is_not_repeated_before_the_back_off() {
        let store = Store::new(FakeScanner::default());
        let task = spec(&["git@down.example:team/a.git"]);

        for _ in 0..3 {
            let PreLaunch::Wait { detail } = settled(&store.keys, &task) else {
                panic!("a scan failure waits");
            };
            assert!(detail.contains("down.example"), "{detail}");
            assert!(detail.contains("Connection refused"), "{detail}");
        }
        assert_eq!(store.scanner.calls().len(), 1, "one scan in the back-off");
        assert!(store.lines().is_empty());

        let retrying = Store::new(FakeScanner::default());
        let keys = retrying
            .keys
            .clone()
            .with_retry_after(Duration::from_millis(100));
        settled(&keys, &task);
        std::thread::sleep(Duration::from_millis(150));
        settled(&keys, &task);
        assert_eq!(retrying.scanner.calls().len(), 2, "scanned again after it");

        let missing = Store::new(FakeScanner {
            missing: true,
            ..FakeScanner::default()
        });
        let PreLaunch::Refuse { reason } = settled(&missing.keys, &task) else {
            panic!("no ssh-keyscan refuses");
        };
        assert!(reason.contains("install OpenSSH"), "{reason}");
    }

    #[test]
    fn a_slow_scan_never_holds_the_launch_and_one_scan_serves_every_waiting_task() {
        let store = Store::new(FakeScanner::gated());
        let first = spec(&["git@slow.example:team/a.git"]);
        let second = spec(&["git@slow.example:team/b.git"]);

        let started = Instant::now();
        let PreLaunch::Wait { detail } = store.keys.record_missing(&first) else {
            panic!("the launch waits for the scan");
        };
        assert!(detail.contains("slow.example"), "{detail}");
        assert!(matches!(
            store.keys.record_missing(&second),
            PreLaunch::Wait { .. }
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "no wait on the scan"
        );

        store.scanner.open();
        assert_eq!(settled(&store.keys, &first), PreLaunch::Proceed);
        assert_eq!(store.keys.record_missing(&second), PreLaunch::Proceed);
        assert_eq!(
            store.scanner.calls(),
            vec![("slow.example".to_string(), 22)],
            "one scan for both tasks"
        );
        assert_eq!(
            store.lines(),
            ["slow.example ssh-ed25519 AAAAkey-of-slow.example"]
        );
    }

    #[test]
    fn a_forgotten_host_is_scanned_again_at_the_next_launch() {
        let store = Store::new(FakeScanner::default());
        let task = spec(&["ssh://git@new.example:2222/team/b.git"]);
        settled(&store.keys, &task);

        assert_eq!(
            store.keys.forget("[new.example]:2222").unwrap(),
            ("[new.example]:2222".to_string(), true)
        );
        assert!(store.lines().is_empty());
        assert!(matches!(
            store.keys.forget("new.example/x"),
            Err(ForgetError::InvalidHost(_))
        ));
        settled(&store.keys, &task);
        assert_eq!(store.scanner.calls().len(), 2);
    }
}
