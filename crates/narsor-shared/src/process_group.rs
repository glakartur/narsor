//! The end of a program that this process started and waits for.
//!
//! A command such as `docker build` or `git fetch` works through helper
//! processes. A stop must reach all of them, so the program leads a process
//! group of its own (`process_group(0)` or `setsid`), and [`stop_group`]
//! returns when nothing of that group is left. A process that makes a session
//! or a group of its own is out of reach.
//!
//! The group is addressed only while its leader is not reaped: until then no
//! other process can get its id. So a wait loop looks with [`has_ended`],
//! which leaves the leader as it is, and reaps it last.

use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// How often a wait looks at the processes.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How long a killed group may take to be gone. It is passed only when the
/// kernel cannot end a process, for example on a disk that does not answer.
const GONE_LIMIT: Duration = Duration::from_secs(5);

/// Makes `command` end by `SIGKILL` together with the thread that starts it,
/// also when `SIGKILL` ends this whole process (Linux only). It reaches the
/// program alone, not its helpers.
///
/// The kernel ties this to the *thread*: start the program on the thread that
/// then waits for it, as the end of any other one would kill it too early.
pub fn end_with_this_thread(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;

        let parent = std::process::id();
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // The parent may have died before the signal was armed.
                if libc::getppid() as u32 != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

/// Whether `child` has ended. It is not reaped: its id stays its own.
pub fn has_ended(child: &Child) -> io::Result<bool> {
    loop {
        // SAFETY: `siginfo_t` is plain data, and `waitid` fills it in.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` lives through the call, and `child` is a child of
        // this process.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            // SAFETY: `waitid` succeeded; without an ended child it is 0.
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Ends the process group that `child` leads and reaps `child`: `SIGTERM`, up
/// to `grace` for the leader to end in order (none with a zero `grace`), then
/// `SIGKILL` for all that is left. Returns when the group is empty.
///
/// `child` must not be reaped yet.
pub fn stop_group(child: &mut Child, grace: Duration) {
    let Ok(group) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    if !grace.is_zero() {
        signal(-group, libc::SIGTERM);
        wait_for_end(child, grace);
    }
    signal(-group, libc::SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
    // The others are reaped by their new parent.
    let limit = Instant::now() + GONE_LIMIT;
    while signal(-group, 0) && Instant::now() < limit {
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// [`stop_group`] for a program that stays in the group of this process, and
/// so can only be ended alone.
pub fn stop_alone(child: &mut Child, grace: Duration) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        signal(pid, libc::SIGTERM);
        wait_for_end(child, grace);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn wait_for_end(child: &Child, grace: Duration) {
    let limit = Instant::now() + grace;
    while matches!(has_ended(child), Ok(false)) && Instant::now() < limit {
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Signals a process, or a group by its negative id. `false`: there is none.
fn signal(target: libc::pid_t, signal: libc::c_int) -> bool {
    // SAFETY: a plain signal to processes that this process started.
    let sent = unsafe { libc::kill(target, signal) } == 0;
    sent || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_program_ends_with_the_thread_that_waits_for_it() {
        // As after a `SIGKILL` of the whole process, which ends every thread.
        let mut child = std::thread::spawn(|| {
            let mut command = Command::new("sleep");
            command.arg("30");
            end_with_this_thread(&mut command);
            command.spawn().unwrap()
        })
        .join()
        .unwrap();

        wait_for_end(&child, Duration::from_secs(5));
        let ended = has_ended(&child).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(ended);
    }
}
