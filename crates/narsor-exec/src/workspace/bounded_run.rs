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
    let read = |reader: thread::JoinHandle<Drained>| reader.join().unwrap_or_default();
    let stdout = read(stdout);
    Ok(Finished {
        success: status.success(),
        code: status.code(),
        stdout_cut: stdout.cut,
        stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
        stderr: String::from_utf8_lossy(&read(stderr).bytes).into_owned(),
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

/// The first `MAX_OUTPUT_BYTES` of a stream, and whether it had more.
#[derive(Default)]
struct Drained {
    bytes: Vec<u8>,
    cut: bool,
}

/// Reads a pipe to its end on its own thread, so a full pipe never stops
/// the process: the first `MAX_OUTPUT_BYTES` are kept, the rest is read and
/// dropped.
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Drained> {
    thread::spawn(move || {
        let mut drained = Drained::default();
        if let Some(mut pipe) = pipe {
            let _ = pipe
                .by_ref()
                .take(MAX_OUTPUT_BYTES)
                .read_to_end(&mut drained.bytes);
            let rest = io::copy(&mut pipe, &mut io::sink()).unwrap_or(0);
            drained.cut = rest > 0;
        }
        drained
    })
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
        let result = run_bounded(shell(&script), Duration::from_millis(200), None);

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
    fn a_program_that_does_not_exist_is_a_spawn_error() {
        let result = run_bounded(
            Command::new("narsor-no-such-program"),
            Duration::from_secs(5),
            None,
        );

        assert!(matches!(result, Err(Stopped::Spawn(_))));
    }

    #[test]
    fn output_over_the_limit_is_cut_and_the_process_still_ends() {
        let script = format!("head -c {} /dev/zero", MAX_OUTPUT_BYTES + 100_000);

        let finished = run_bounded(shell(&script), Duration::from_secs(20), None)
            .unwrap_or_else(|_| panic!("the process did not end by itself"));

        assert!(finished.success);
        assert!(finished.stdout_cut);
        assert_eq!(finished.stdout.len() as u64, MAX_OUTPUT_BYTES);
    }
}
