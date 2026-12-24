//! A child process that runs for at most a time limit. Used for `git`
//! commands whose remote the server does not control (branch listing,
//! shared catalog set fetches), so a slow or hostile remote cannot hold a
//! server thread.

use std::io::{self, Read};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use narsor_shared::cancel::CancelToken;
use narsor_shared::process_group::{has_ended, stop_alone, stop_group};

/// The most of each output stream that is read.
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long the output is read after the process ended. What the process
/// wrote is in the pipe by then; a longer wait is only for a program that it
/// left behind, for example a cache of a credential helper.
const OUTPUT_GRACE: Duration = Duration::from_secs(2);

/// How long an attended process may take to end after a cancel: git removes
/// its unfinished files.
const ATTENDED_STOP_GRACE: Duration = Duration::from_secs(2);

/// What a process that ended by itself left.
pub struct Finished {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Whether stdout was longer than `MAX_OUTPUT_BYTES` and was cut.
    pub stdout_cut: bool,
}

impl Finished {
    /// Why a git command that ended without success failed: its stderr, or
    /// its exit status when it said nothing. `step` names the git command
    /// (`git <step>`); without it the text is about `git`, and stderr is
    /// given as it is.
    pub fn failure_text(&self, step: Option<&str>) -> String {
        let command = step.map_or_else(|| "git".to_string(), |step| format!("git {step}"));
        let said = self.stderr.trim();
        if !said.is_empty() {
            return match step {
                Some(_) => format!("{command} failed: {said}"),
                None => said.to_string(),
            };
        }
        match self.code {
            Some(code) => format!("{command} exited with status {code}"),
            None => format!("{command} was stopped by a signal"),
        }
    }
}

/// Why a process did not end by itself.
pub enum Stopped {
    /// The process could not be started.
    Spawn(io::Error),
    /// The process passed the time limit and was killed.
    TimedOut,
    /// The caller cancelled the run, and the process is gone.
    Cancelled,
    /// Waiting for the process failed.
    Wait(io::Error),
}

/// Runs `command` with no input, kills it after `limit` or on `cancel`, and
/// returns its exit status and output.
///
/// The process runs in its own process group and a stop kills the whole
/// group: `git fetch` writes through helper processes (`index-pack`,
/// `remote-https`) that would otherwise go on writing after their parent is
/// killed.
pub fn run_bounded_until(
    mut command: Command,
    limit: Duration,
    cancel: &CancelToken,
) -> Result<Finished, Stopped> {
    command.process_group(0);
    run(command, Some(limit), cancel)
}

/// [`run_bounded_until`], and the process has no controlling terminal: a
/// program that opens `/dev/tty` to ask something fails at once. In a process
/// group alone it would stop, and wait there until the limit.
pub fn run_detached(
    mut command: Command,
    limit: Duration,
    cancel: &CancelToken,
) -> Result<Finished, Stopped> {
    // SAFETY: `setsid` is async-signal-safe, takes nothing and touches no
    // memory. The new session is also a new process group, so a stop ends
    // all of it.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    run(command, Some(limit), cancel)
}

/// Runs `command` for a person who waits for it: it stays in the process
/// group of this process, so it can ask on the terminal and Ctrl-C reaches
/// it. It has no time limit. A cancel ends the process alone; its helpers end
/// when it closes their pipes.
pub fn run_attended(command: Command, cancel: &CancelToken) -> Result<Finished, Stopped> {
    run(command, None, cancel)
}

/// `limit` is `None` for a process that does not lead a group of its own.
fn run(
    mut command: Command,
    limit: Option<Duration>,
    cancel: &CancelToken,
) -> Result<Finished, Stopped> {
    if cancel.is_cancelled() {
        return Err(Stopped::Cancelled);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Stopped::Spawn)?;
    let stdout = Drain::start(child.stdout.take());
    let stderr = Drain::start(child.stderr.take());

    let deadline = limit.map(|limit| Instant::now() + limit);
    let status = loop {
        let stop = match has_ended(&child) {
            _ if cancel.is_cancelled() => Stopped::Cancelled,
            Ok(true) => break child.wait().map_err(Stopped::Wait)?,
            Ok(false) if deadline.is_some_and(|at| Instant::now() >= at) => Stopped::TimedOut,
            Ok(false) => {
                thread::sleep(POLL_INTERVAL);
                continue;
            }
            Err(error) => Stopped::Wait(error),
        };
        match limit {
            Some(_) => stop_group(&mut child, Duration::ZERO),
            None => stop_alone(&mut child, ATTENDED_STOP_GRACE),
        }
        return Err(stop);
    };
    let read_until = Instant::now() + OUTPUT_GRACE;
    let stdout = stdout.finish(read_until);
    let stderr = stderr.finish(read_until);
    Ok(Finished {
        success: status.success(),
        code: status.code(),
        stdout_cut: stdout.cut,
        stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
    })
}

/// The first `MAX_OUTPUT_BYTES` of a stream, and whether it had more.
#[derive(Default)]
struct Drained {
    bytes: Vec<u8>,
    cut: bool,
}

/// Reads a pipe to its end on its own thread, so a full pipe never stops
/// the process: the first `MAX_OUTPUT_BYTES` are kept, the rest is read and
/// dropped.
struct Drain {
    thread: thread::JoinHandle<()>,
    drained: Arc<Mutex<Drained>>,
}

impl Drain {
    fn start(pipe: Option<impl Read + Send + 'static>) -> Self {
        let drained = Arc::new(Mutex::new(Drained::default()));
        let shared = Arc::clone(&drained);
        let thread = thread::spawn(move || {
            let Some(mut pipe) = pipe else { return };
            let mut buffer = [0; 16 * 1024];
            loop {
                let read = match pipe.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                };
                let mut drained = shared.lock().unwrap_or_else(PoisonError::into_inner);
                let kept = read.min(MAX_OUTPUT_BYTES - drained.bytes.len());
                drained.bytes.extend_from_slice(&buffer[..kept]);
                drained.cut |= kept < read;
            }
        });
        Self { thread, drained }
    }

    /// What was read when the pipe closed, or at `until`.
    fn finish(self, until: Instant) -> Drained {
        while !self.thread.is_finished() && Instant::now() < until {
            thread::sleep(POLL_INTERVAL);
        }
        std::mem::take(&mut *self.drained.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.arg("-c").arg(script);
        command
    }

    fn is_alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn a_process_over_the_limit_is_stopped_with_its_background_children() {
        let scratch = std::env::temp_dir().join(format!("narsor-bounded-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).unwrap();
        let pid_file = scratch.join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());

        let started = Instant::now();
        let result = run_bounded_until(
            shell(&script),
            Duration::from_millis(200),
            &CancelToken::default(),
        );

        assert!(matches!(result, Err(Stopped::TimedOut)));
        assert!(started.elapsed() < Duration::from_secs(5));
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The killed child may take a moment to be reaped by its new parent.
        let gone_by = Instant::now() + Duration::from_secs(2);
        while is_alive(pid) && Instant::now() < gone_by {
            thread::sleep(POLL_INTERVAL);
        }
        assert!(!is_alive(pid), "the background child {pid} still runs");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_program_that_stays_behind_with_the_output_does_not_hold_the_answer() {
        let started = Instant::now();

        let finished = run_detached(
            shell("sleep 30 & echo $!"),
            Duration::from_secs(20),
            &CancelToken::default(),
        )
        .unwrap_or_else(|_| panic!("the process did not end by itself"));

        assert!(finished.success);
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid: libc::pid_t = finished.stdout.trim().parse().unwrap();
        // SAFETY: only a signal to the `sleep` that this test started.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    #[test]
    fn a_program_that_does_not_exist_is_a_spawn_error() {
        let result = run_bounded_until(
            Command::new("narsor-no-such-program"),
            Duration::from_secs(5),
            &CancelToken::default(),
        );

        assert!(matches!(result, Err(Stopped::Spawn(_))));
    }

    #[test]
    fn output_over_the_limit_is_cut_and_the_process_still_ends() {
        let script = format!("head -c {} /dev/zero", MAX_OUTPUT_BYTES + 100_000);

        let finished = run_bounded_until(
            shell(&script),
            Duration::from_secs(20),
            &CancelToken::default(),
        )
        .unwrap_or_else(|_| panic!("the process did not end by itself"));

        assert!(finished.success);
        assert!(finished.stdout_cut);
        assert_eq!(finished.stdout.len(), MAX_OUTPUT_BYTES);
    }
}
