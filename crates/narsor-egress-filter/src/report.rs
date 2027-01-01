//! Reports blocked attempts to the Narsor server.
//!
//! Repeated blocks of one target, port and kind merge into one record with
//! a count and the first and last time. At most [`MAX_PENDING_RECORDS`]
//! records wait; at the cap the records that wait are kept and a block of a
//! new key is dropped and counted (repeats still merge), so that a task
//! cannot push an earlier attempt out with a flood of new names. The count
//! of dropped blocks is logged when the next batch goes out. At most one batch of at most
//! [`MAX_REPORT_RECORDS`] records goes out every [`REPORT_INTERVAL`], one
//! send at a time. A failed send keeps its records for the next batch; a
//! batch that the server refuses as invalid (400) is dropped, so that one
//! bad record cannot stop all later reports of the task.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use narsor_model::domain::task_egress::{
    safe_target, EgressAttempt, EgressAttemptReport, EgressCheckKind, MAX_ATTEMPT_COUNT,
    MAX_REPORT_RECORDS,
};

/// How often the filter sends a batch at most.
pub const REPORT_INTERVAL: Duration = Duration::from_secs(10);
/// The most merged records that wait for a send; the server keeps no more
/// for one task. At the cap a record of a new key is dropped.
pub const MAX_PENDING_RECORDS: usize = 200;
/// The server route that takes the reports, below the control-plane URL.
pub const ATTEMPTS_ROUTE: &str = "/egress-filter/v1/attempts";

/// How one send ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// The server took the batch.
    Delivered,
    /// The server refused the batch as invalid (400): it is dropped.
    Rejected(String),
    /// The batch did not arrive (network, other status): it is kept.
    Failed(String),
}

/// A send in progress.
pub type Sending = Pin<Box<dyn Future<Output = SendOutcome> + Send>>;

/// Sends one report to the server.
pub trait ReportSender: Send + Sync {
    fn send(&self, report: EgressAttemptReport) -> Sending;
}

type Key = (String, u16, EgressCheckKind);

/// The blocked attempts that wait for a send, merged per target, port and
/// kind.
#[derive(Debug, Default)]
pub struct Reporter {
    pending: Mutex<HashMap<Key, EgressAttempt>>,
    /// The blocks of new keys dropped at the cap since the last batch.
    dropped: AtomicU64,
}

impl Reporter {
    /// Records one blocked attempt to `target` on `port` at `at`. A target
    /// that the record rules refuse is kept in their safe form.
    pub fn blocked(&self, target: &str, port: u16, kind: EgressCheckKind, at: DateTime<Utc>) {
        let attempt = EgressAttempt {
            target: safe_target(target),
            port,
            kind,
            count: 1,
            first_at: at,
            last_at: at,
        };
        if !merge(&mut self.lock(), attempt) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Sends one batch with `sender`, if records wait.
    pub async fn flush(&self, sender: &dyn ReportSender) {
        let records = self.take_batch();
        if records.is_empty() {
            return;
        }
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            tracing::warn!(
                dropped,
                limit = MAX_PENDING_RECORDS,
                "blocked attempts to new targets were not reported: too many targets wait"
            );
        }
        let report = EgressAttemptReport {
            records: records.clone(),
        };
        match sender.send(report).await {
            SendOutcome::Delivered => {}
            SendOutcome::Rejected(reason) => {
                tracing::warn!(
                    records = records.len(),
                    %reason,
                    "the server refused a report of blocked attempts; it is dropped"
                );
            }
            SendOutcome::Failed(reason) => {
                tracing::warn!(
                    records = records.len(),
                    %reason,
                    "a report of blocked attempts did not arrive; it goes with the next one"
                );
                let mut pending = self.lock();
                for record in records {
                    if !merge(&mut pending, record) {
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// Takes the at most [`MAX_REPORT_RECORDS`] records that wait longest.
    fn take_batch(&self) -> Vec<EgressAttempt> {
        let mut pending = self.lock();
        let mut keys: Vec<(DateTime<Utc>, Key)> = pending
            .iter()
            .map(|(key, record)| (record.first_at, key.clone()))
            .collect();
        keys.sort();
        keys.into_iter()
            .take(MAX_REPORT_RECORDS)
            .filter_map(|(_, key)| pending.remove(&key))
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, EgressAttempt>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends a batch every [`REPORT_INTERVAL`], for ever.
    pub async fn run(self: Arc<Self>, sender: Arc<dyn ReportSender>) {
        let mut ticks = tokio::time::interval(REPORT_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            self.flush(sender.as_ref()).await;
        }
    }
}

/// Adds `attempt` to the record of its key: the counts add up to at most
/// [`MAX_ATTEMPT_COUNT`], the times widen. A new key beyond
/// [`MAX_PENDING_RECORDS`] is dropped: returns `false` then.
fn merge(pending: &mut HashMap<Key, EgressAttempt>, attempt: EgressAttempt) -> bool {
    let key = (attempt.target.clone(), attempt.port, attempt.kind);
    if let Some(record) = pending.get_mut(&key) {
        record.count = record
            .count
            .saturating_add(attempt.count)
            .min(MAX_ATTEMPT_COUNT);
        record.first_at = record.first_at.min(attempt.first_at);
        record.last_at = record.last_at.max(attempt.last_at);
        return true;
    }
    if pending.len() >= MAX_PENDING_RECORDS {
        return false;
    }
    pending.insert(key, attempt);
    true
}

/// Sends the reports over HTTP to the Narsor server, with the reporter
/// credential that the controller mounts into the filter container.
pub struct HttpReportSender {
    client: reqwest::Client,
    url: String,
    credential_file: PathBuf,
}

impl HttpReportSender {
    /// A sender to `control_plane_url` that reads the credential from
    /// `credential_file` for each send. `client` resolves names as the
    /// filter does.
    pub fn new(client: reqwest::Client, control_plane_url: &str, credential_file: PathBuf) -> Self {
        Self {
            client,
            url: format!(
                "{}{ATTEMPTS_ROUTE}",
                control_plane_url.trim_end_matches('/')
            ),
            credential_file,
        }
    }
}

impl ReportSender for HttpReportSender {
    fn send(&self, report: EgressAttemptReport) -> Sending {
        let client = self.client.clone();
        let url = self.url.clone();
        let credential_file = self.credential_file.clone();
        Box::pin(async move {
            let credential = match tokio::fs::read_to_string(&credential_file).await {
                Ok(credential) => credential.trim().to_string(),
                Err(error) => {
                    return SendOutcome::Failed(format!(
                        "the reporter credential {} cannot be read: {error}",
                        credential_file.display()
                    ))
                }
            };
            let response = client
                .post(&url)
                .bearer_auth(credential)
                .json(&report)
                .send()
                .await;
            match response {
                Ok(response) if response.status().is_success() => SendOutcome::Delivered,
                Ok(response) if response.status() == reqwest::StatusCode::BAD_REQUEST => {
                    let body = response.text().await.unwrap_or_default();
                    SendOutcome::Rejected(body.chars().take(200).collect())
                }
                Ok(response) => {
                    SendOutcome::Failed(format!("the server answered {}", response.status()))
                }
                Err(error) => SendOutcome::Failed(error.to_string()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::RecordingSender;
    use chrono::TimeZone;

    fn at(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, second).unwrap()
    }

    #[tokio::test]
    async fn repeated_blocks_are_sent_as_one_record_with_a_count() {
        let reporter = Reporter::default();
        for second in [1, 2, 3] {
            reporter.blocked("blocked.example.com", 443, EgressCheckKind::Tls, at(second));
        }
        let failing = RecordingSender::answering([SendOutcome::Failed("timeout".to_string())]);
        let delivering = RecordingSender::answering([SendOutcome::Delivered]);

        reporter.flush(&failing).await;
        reporter.flush(&delivering).await;
        reporter.flush(&delivering).await;

        let expected = EgressAttempt {
            target: "blocked.example.com".to_string(),
            port: 443,
            kind: EgressCheckKind::Tls,
            count: 3,
            first_at: at(1),
            last_at: at(3),
        };
        assert_eq!(failing.records(), vec![vec![expected.clone()]]);
        assert_eq!(
            delivering.records(),
            vec![vec![expected]],
            "the failed batch goes out again, once"
        );
    }

    #[tokio::test]
    async fn a_bad_record_does_not_stop_later_reports() {
        let reporter = Reporter::default();
        for _ in 0..=MAX_ATTEMPT_COUNT {
            reporter.blocked("_sip._tcp.example.com", 53, EgressCheckKind::Dns, at(1));
        }
        let sender = RecordingSender::answering([
            SendOutcome::Rejected("invalid_egress_attempt".to_string()),
            SendOutcome::Delivered,
        ]);

        reporter.flush(&sender).await;
        reporter.blocked("other.example.com", 53, EgressCheckKind::Dns, at(2));
        reporter.flush(&sender).await;

        let batches = sender.reports();
        assert_eq!(batches.len(), 2);
        let first = &batches[0];
        assert_eq!(first.problem(), None, "{first:?}");
        assert_eq!(first.records.len(), 1);
        assert!(first.records[0].target.starts_with('~'), "{first:?}");
        assert_eq!(first.records[0].count, MAX_ATTEMPT_COUNT);
        let targets: Vec<&str> = batches[1]
            .records
            .iter()
            .map(|record| record.target.as_str())
            .collect();
        assert_eq!(
            targets,
            ["other.example.com"],
            "the refused batch is dropped"
        );
    }

    /// A task cannot push its one real attempt out with a flood of new
    /// names before the next send.
    #[tokio::test]
    async fn a_real_attempt_made_first_survives_a_flood_past_the_cap() {
        let reporter = Reporter::default();
        reporter.blocked("exfil.example.com", 443, EgressCheckKind::Tls, at(1));
        for index in 0..MAX_PENDING_RECORDS + 50 {
            reporter.blocked(
                &format!("junk{index}.example.com"),
                53,
                EgressCheckKind::Dns,
                at(2),
            );
        }
        reporter.blocked("exfil.example.com", 443, EgressCheckKind::Tls, at(3));
        let sender = RecordingSender::delivering();

        for _ in 0..MAX_PENDING_RECORDS.div_ceil(MAX_REPORT_RECORDS) + 1 {
            reporter.flush(&sender).await;
        }

        let sent = sender.records().concat();
        assert_eq!(
            sent.len(),
            MAX_PENDING_RECORDS,
            "new names past the cap are dropped"
        );
        let real = sent
            .iter()
            .find(|record| record.target == "exfil.example.com")
            .expect("the real attempt is reported");
        assert_eq!((real.count, real.first_at, real.last_at), (2, at(1), at(3)));
    }
}
