//! The signals that end a client.
//!
//! A build, a push or a script leads a process group of its own, so a Ctrl-C
//! on the terminal does not reach it, and the end of the client would leave
//! it running. A client therefore takes the signals itself and calls
//! [`CatalogueClient::shutdown`] before it ends.

use std::future::Future;
use std::io;

use tokio::signal::unix::{signal, Signal, SignalKind};

use crate::client::CatalogueClient;

/// A signal that asks the program to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopSignal(i32);

impl StopSignal {
    /// The exit code of a program that this signal ended, as a shell gives it.
    pub fn exit_code(self) -> i32 {
        128 + self.0
    }
}

/// INT, TERM and HUP.
///
/// From [`Self::listen`] on they do not end this program any more, also after
/// this value is gone: make it once, and end the program after
/// [`Self::next`].
#[derive(Debug)]
pub struct StopSignals {
    interrupt: Signal,
    terminate: Signal,
    hangup: Signal,
}

impl StopSignals {
    /// Needs a tokio runtime with its IO driver.
    pub fn listen() -> io::Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    /// Waits for the next signal. None is lost between two calls.
    pub async fn next(&mut self) -> StopSignal {
        let kind = tokio::select! {
            _ = self.interrupt.recv() => SignalKind::interrupt(),
            _ = self.terminate.recv() => SignalKind::terminate(),
            _ = self.hangup.recv() => SignalKind::hangup(),
        };
        StopSignal(kind.as_raw_value())
    }
}

impl CatalogueClient {
    /// Runs `work`, an action with this client, until it ends or a signal
    /// comes. After a signal it calls [`Self::shutdown`] and gives the signal:
    /// nothing that the client started runs any more, and the program can end
    /// with [`StopSignal::exit_code`].
    pub async fn until_signal<T>(
        &self,
        signals: &mut StopSignals,
        work: impl Future<Output = T>,
    ) -> Result<T, StopSignal> {
        let stopped = tokio::select! {
            result = work => return Ok(result),
            stopped = signals.next() => stopped,
        };
        self.shutdown().await;
        Err(stopped)
    }
}
