//! What the inputs of the sidecar share: the current allowlist, the names
//! that the filter's resolver answered, and the reporter of blocks.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::Utc;
use narsor_model::domain::task_egress::EgressCheckKind;

use crate::allowlist_file::CurrentAllowlist;
use crate::policy::{decide, Attempt, Decision};
use crate::report::Reporter;
use crate::resolved::ResolvedTable;

/// The state that the transparent input and the DNS input judge with.
#[derive(Debug)]
pub struct Filter {
    allowlist: Arc<CurrentAllowlist>,
    resolved: Mutex<ResolvedTable>,
    reporter: Arc<Reporter>,
}

impl Filter {
    pub fn new(allowlist: Arc<CurrentAllowlist>, reporter: Arc<Reporter>) -> Self {
        Self {
            allowlist,
            resolved: Mutex::default(),
            reporter,
        }
    }

    /// Decides `attempt` against the current allowlist and answers, now.
    pub fn decide(&self, attempt: &Attempt) -> Decision {
        let allowlist = self.allowlist.get();
        let resolved = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        decide(attempt, &allowlist, &resolved, Instant::now())
    }

    /// Remembers that the resolver answered the listed `name` with `ip`,
    /// valid for `ttl`.
    pub fn answered(&self, name: &str, ip: Ipv4Addr, ttl: Duration) {
        self.resolved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(name, [ip], ttl, Instant::now());
    }

    /// Logs and reports one blocked attempt.
    pub fn blocked(&self, target: &str, port: u16, kind: EgressCheckKind) {
        tracing::info!(
            kind = ?kind,
            target = %narsor_model::domain::task_egress::safe_target(target),
            port,
            "blocked an egress attempt of the task"
        );
        self.reporter.blocked(target, port, kind, Utc::now());
    }
}
