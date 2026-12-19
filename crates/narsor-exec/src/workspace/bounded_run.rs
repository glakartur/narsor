//! A child process that runs for at most a time limit, and that a watch can
//! stop early. Used for `git` commands whose remote the server does not
//! control (branch listing, shared catalog set fetches), so a slow or hostile
//! remote cannot hold a server thread or fill its disk.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// The most of each output stream that is read.
const MAX_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// What a process that ended by itself left.
pub(crate) struct Finished {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Whether stdout reached `MAX_OUTPUT_BYTES` and may be cut.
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
pub(crate) enum Stopped {
    /// The process could not be started.
    Spawn(io::Error),
    /// The process passed the time limit and was killed.
    TimedOut,
    /// The watch asked to stop the process, for this reason.
    Watch(String),
    /// Waiting for the process failed.
    Wait(io::Error),
}

/// A check that runs every `every` while the process runs. When it returns
/// a reason, the process is killed.
pub(crate) struct Watch<'a> {
    pub every: Duration,
    pub check: &'a mut dyn FnMut() -> Option<String>,
}

/// Runs `command` with no input, kills it after `limit` or when `watch` asks,
/// and returns its exit status and output.
///
/// On Unix the process runs in its own process group and a stop kills the
/// whole group: `git fetch` writes through helper processes (`index-pack`,
/// `remote-https`) that would otherwise go on writing after their parent is
/// killed.
pub(crate) fn run_bounded(
    mut command: Command,
    limit: Duration,
    mut watch: Option<Watch<'_>>,
) -> Result<Finished, Stopped> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Stopped::Spawn)?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let started = Instant::now();
    let deadline = started + limit;
    let mut next_watch = watch.as_ref().map(|watch| started + watch.every);
    let status = loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => Some(Stopped::TimedOut),
            Ok(None) => match (&mut watch, next_watch) {
                (Some(watch), Some(at)) if Instant::now() >= at => {
                    next_watch = Some(Instant::now() + watch.every);
                    (watch.check)().map(Stopped::Watch)
                }
                _ => None,
            },
            Err(error) => Some(Stopped::Wait(error)),
        };
        if let Some(stop) = stop {
            kill(&mut child);
            let _ = child.wait();
            return Err(stop);
        }
        thread::sleep(POLL_INTERVAL);
    };
    let bytes = |reader: thread::JoinHandle<Vec<u8>>| reader.join().unwrap_or_default();
    let stdout = bytes(stdout);
    Ok(Finished {
        success: status.success(),
        code: status.code(),
        stdout_cut: stdout.len() as u64 >= MAX_OUTPUT_BYTES,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&bytes(stderr)).into_owned(),
    })
}

fn kill(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: `killpg` takes two integers and touches no memory of ours.
        // `pgid` is the group that `process_group(0)` made for this child.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// Reads a pipe on its own thread, so a full pipe never stops the process.
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(MAX_OUTPUT_BYTES).read_to_end(&mut bytes);
        }
        bytes
    })
}
