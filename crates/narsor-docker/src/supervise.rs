//! One program with a time limit and a cancel, whose output is read while it
//! runs. The calls of an engine and the `version` scripts run through it.

use std::io::{self, Read};
use std::process::{Child, ExitStatus};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use narsor_shared::cancel::CancelToken;
use narsor_shared::process_group::{has_ended, stop_group};

/// How often a running program is checked for its end and for a cancel.
const WAIT_STEP: Duration = Duration::from_millis(10);

/// How long the output is read after the program ended. What it wrote is in
/// the pipe by then; a longer wait is only for something that it left behind.
const OUTPUT_GRACE: Duration = Duration::from_secs(2);

/// Which stream a piece of output is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    Out,
    Err,
}

/// When a program must end.
pub(crate) struct Limits<'a> {
    pub timeout: Duration,
    pub cancel: &'a CancelToken,
    /// How long it may take to end in order after a cancel.
    pub stop_grace: Duration,
    /// Whether what it left in its group ends with it.
    pub ends_leftovers: bool,
}

/// Why a program did not end by itself. Its group is gone then.
#[derive(Debug)]
pub(crate) enum Stopped {
    TimedOut,
    Cancelled,
    /// It could not be waited for.
    Wait(io::Error),
}

/// Waits for `child`, which leads a process group, and hands its piped output
/// to `on_output` as it comes.
pub(crate) fn supervise(
    mut child: Child,
    limits: &Limits<'_>,
    on_output: &mut dyn FnMut(Stream, &[u8]),
) -> Result<ExitStatus, Stopped> {
    let (sender, pieces) = mpsc::channel();
    if let Some(pipe) = child.stdout.take() {
        read_pieces(pipe, Stream::Out, sender.clone());
    }
    if let Some(pipe) = child.stderr.take() {
        read_pieces(pipe, Stream::Err, sender.clone());
    }
    drop(sender);
    let deadline = Instant::now() + limits.timeout;
    let mut is_open = true;
    let mut ended_at = None;
    // From then on the id of the group can belong to another program.
    let mut is_reaped = false;
    loop {
        if is_open {
            match pieces.recv_timeout(WAIT_STEP) {
                Ok((stream, bytes)) => on_output(stream, &bytes),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => is_open = false,
            }
        } else if ended_at.is_none() {
            std::thread::sleep(WAIT_STEP);
        }
        if limits.cancel.is_cancelled() {
            if !is_reaped {
                stop_group(&mut child, limits.stop_grace);
            }
            return Err(Stopped::Cancelled);
        }
        if ended_at.is_none() {
            match has_ended(&child) {
                Ok(true) => {
                    ended_at = Some(Instant::now());
                    if limits.ends_leftovers {
                        stop_group(&mut child, Duration::ZERO);
                        is_reaped = true;
                    }
                }
                Ok(false) if Instant::now() >= deadline => {
                    stop_group(&mut child, Duration::ZERO);
                    return Err(Stopped::TimedOut);
                }
                Ok(false) => {}
                Err(error) => {
                    stop_group(&mut child, Duration::ZERO);
                    return Err(Stopped::Wait(error));
                }
            }
        }
        if ended_at.is_some_and(|at| !is_open || at.elapsed() >= OUTPUT_GRACE) {
            return child.wait().map_err(Stopped::Wait);
        }
    }
}

/// Reads `pipe` to its end on a thread of its own, so a full pipe never stops
/// the program.
fn read_pieces(
    mut pipe: impl Read + Send + 'static,
    stream: Stream,
    pieces: mpsc::Sender<(Stream, Vec<u8>)>,
) {
    std::thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => return,
                Ok(read) => {
                    if pieces.send((stream, buffer[..read].to_vec())).is_err() {
                        return;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    });
}

/// The longest line that is handed on in one piece.
const MAX_LINE_BYTES: usize = 8 * 1024;

/// Cuts output into lines. A carriage return ends one too: a progress bar
/// writes its next state after it.
#[derive(Default)]
pub(crate) struct Lines(Vec<u8>);

impl Lines {
    /// Hands each line that `bytes` completes to `on_line`.
    pub fn push(&mut self, bytes: &[u8], on_line: &mut dyn FnMut(String)) {
        for byte in bytes {
            if matches!(byte, b'\n' | b'\r') {
                self.end(on_line);
                continue;
            }
            self.0.push(*byte);
            if self.0.len() == MAX_LINE_BYTES {
                self.end(on_line);
            }
        }
    }

    /// Hands on what is left of the last line. Empty lines are left out.
    pub fn end(&mut self, on_line: &mut dyn FnMut(String)) {
        let line = String::from_utf8_lossy(&self.0).trim_end().to_string();
        self.0.clear();
        if !line.is_empty() {
            on_line(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_becomes_whole_lines_however_it_arrives_and_none_grows_without_end() {
        let mut lines = Lines::default();
        let mut seen = Vec::new();
        let mut on_line = |line| seen.push(line);
        for piece in ["Step ", "1\r\n\n10%\r20%\r", "za\u{17c}", "\nlast"] {
            lines.push(piece.as_bytes(), &mut on_line);
        }
        lines.end(&mut on_line);
        lines.push(&[b'x'; MAX_LINE_BYTES + 1], &mut on_line);

        assert_eq!(seen[..5], ["Step 1", "10%", "20%", "za\u{17c}", "last"]);
        assert_eq!(seen[5].len(), MAX_LINE_BYTES);
    }
}
