//! The one way to stop work that blocks: a flag that its wait loops read.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// Stops work until it is [sealed](Self::seal). A clone is the same token.
///
/// The work that got it checks it while it waits, ends the processes that it
/// started, and only then returns.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicU8>);

impl CancelToken {
    const OPEN: u8 = 0;
    const CANCELLED: u8 = 1;
    const SEALED: u8 = 2;

    /// Asks the work to stop. `false`: it is too late, the token is sealed.
    pub fn cancel(&self) -> bool {
        self.leave_open(Self::CANCELLED) != Self::SEALED
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::CANCELLED
    }

    /// Ends the time in which a cancel is possible. `false`: it was cancelled.
    pub fn seal(&self) -> bool {
        self.leave_open(Self::SEALED) != Self::CANCELLED
    }

    fn leave_open(&self, next: u8) -> u8 {
        match self
            .0
            .compare_exchange(Self::OPEN, next, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => next,
            Err(found) => found,
        }
    }
}
