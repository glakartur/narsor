//! What a queue or an automation of the catalogue may say: its schedule, its
//! secrets, its limits, and the key of a (queue, automation) pair. The
//! records of what happens at run time are in the engine.

use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::schedule_expr::CronSchedule;
use crate::domain::observer_name::{
    name_like_problem, qualified_automation_name_problem, qualified_queue_name_problem,
};
use crate::persistence::PersistenceError;

/// Result alias of automation runtime operations.
pub type Result<T> = std::result::Result<T, ObserverError>;

/// Why an operation on the automations' runtime state was refused or failed.
///
/// Every refusal leaves the stored files untouched: the store validates
/// before it writes.
#[derive(Debug, Error)]
pub enum ObserverError {
    /// The underlying file store failed.
    #[error(transparent)]
    Persistence(#[from] PersistenceError),

    /// An advisory lock could not be taken.
    #[error("cannot lock '{path}': {source}")]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// A value a catalogue file or a caller gave is not acceptable.
    #[error("invalid {field}: {reason}")]
    Invalid {
        /// What was refused.
        field: &'static str,
        /// Why.
        reason: String,
    },

    /// A stored record has a schema version this build does not understand.
    #[error("record '{what}' has unsupported version {version}")]
    UnsupportedRecordVersion {
        /// Which file.
        what: String,
        /// Its version.
        version: u32,
    },

    /// A record was handed to the store under another pair's lock, or a
    /// record names another pair than its file: a bug, or a file moved by
    /// hand.
    #[error("record of '{record}' used under the lock of '{lock}'")]
    LockMismatch {
        /// The pair the lock is for.
        lock: AutomationKey,
        /// The pair the record names.
        record: AutomationKey,
    },
}

impl ObserverError {
    /// An [`ObserverError::Invalid`] refusal.
    pub fn invalid(field: &'static str, reason: impl Into<String>) -> Self {
        Self::Invalid {
            field,
            reason: reason.into(),
        }
    }

    /// Whether this is a file that exists but cannot be parsed: no build
    /// can read it, so rewriting it loses nothing. A file of a newer
    /// version is not corrupt.
    pub fn is_corrupt_file(&self) -> bool {
        matches!(
            self,
            Self::Persistence(PersistenceError::Deserialize { .. })
        )
    }
}

/// Shortest interval a queue may have (R17), and the shortest gap
/// between two fires of a cron schedule (R28): it protects the API limits
/// of the source.
pub const MIN_INTERVAL_SECS: u64 = 60;

/// Longest interval a queue may have (30 days). Keeps every deadline the
/// scheduler computes far inside what a timestamp can hold.
pub const MAX_INTERVAL_SECS: u64 = 30 * 24 * 60 * 60;

/// Largest condition, serialized as JSON.
pub const MAX_CONDITION_BYTES: usize = 64 * 1024;

/// Most secret references one automation may hold.
pub const MAX_SECRET_REFS: usize = 32;

/// Largest script version.
pub const MAX_SCRIPT_BYTES: usize = 256 * 1024;

/// Validates a name-like value ([`name_like_problem`]).
fn validate_name_like(field: &'static str, value: &str, allow_dot: bool) -> Result<()> {
    match name_like_problem(value, allow_dot) {
        None => Ok(()),
        Some(reason) => Err(ObserverError::invalid(field, reason)),
    }
}

/// One (queue, automation) pair of the catalogue: the scheduling unit, and
/// the key of its runtime record (R2).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AutomationKey {
    /// The queue, a catalogue file stem, or `<prefix>/<stem>` for a queue
    /// of a shared catalog set.
    pub queue: String,
    /// The automation, a catalogue directory name, or `<prefix>/<name>`
    /// for an automation of a shared catalog set.
    pub automation: String,
}

impl AutomationKey {
    /// The pair of `queue` and `automation`, both checked as the
    /// catalogue checks them: plain or qualified names, which the state
    /// paths encode as one folder each.
    pub fn new(queue: impl Into<String>, automation: impl Into<String>) -> Result<Self> {
        let key = Self {
            queue: queue.into(),
            automation: automation.into(),
        };
        key.validate()?;
        Ok(key)
    }

    /// Refuses a queue or automation name that is neither a plain nor a
    /// qualified name.
    pub fn validate(&self) -> Result<()> {
        if let Some(reason) = qualified_queue_name_problem(&self.queue) {
            return Err(ObserverError::invalid("queue", reason));
        }
        if let Some(reason) = qualified_automation_name_problem(&self.automation) {
            return Err(ObserverError::invalid("automation", reason));
        }
        Ok(())
    }
}

impl fmt::Display for AutomationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.queue, self.automation)
    }
}

/// When the automations of a queue run (R28): an interval, or a five-field cron
/// expression in UTC. Exactly one of the two ([`ScheduleConfig::from_parts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleConfig {
    /// Seconds between two scheduled runs; at least [`MIN_INTERVAL_SECS`].
    Interval {
        /// The interval.
        secs: u64,
    },
    /// The fire times of a cron expression.
    Cron(CronSchedule),
}

/// `secs` seconds; a count too large for a duration is the largest one.
pub fn secs_duration(secs: u64) -> chrono::Duration {
    i64::try_from(secs)
        .ok()
        .and_then(chrono::Duration::try_seconds)
        .unwrap_or(chrono::Duration::MAX)
}

/// `at` plus `secs` seconds, the latest instant when that is too far.
fn after_secs(at: DateTime<Utc>, secs: u64) -> DateTime<Utc> {
    at.checked_add_signed(secs_duration(secs))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

impl ScheduleConfig {
    /// The schedule an owner asks for: exactly one of an interval and a
    /// cron expression, each checked.
    pub fn from_parts(interval_secs: Option<u64>, cron: Option<String>) -> Result<Self> {
        let schedule = match (interval_secs, cron) {
            (Some(_), Some(_)) => {
                return Err(ObserverError::invalid(
                    "schedule",
                    "give either an interval or a cron expression, not both",
                ))
            }
            (None, None) => {
                return Err(ObserverError::invalid(
                    "schedule",
                    "give an interval or a cron expression",
                ))
            }
            (Some(secs), None) => Self::Interval { secs },
            (None, Some(cron)) => Self::Cron(CronSchedule::parse(&cron)?),
        };
        schedule.validate()?;
        Ok(schedule)
    }

    /// The interval in seconds, for an interval schedule.
    pub fn interval_secs(&self) -> Option<u64> {
        match self {
            Self::Interval { secs } => Some(*secs),
            Self::Cron(_) => None,
        }
    }

    /// The cron expression, for a cron schedule.
    pub fn cron(&self) -> Option<&CronSchedule> {
        match self {
            Self::Interval { .. } => None,
            Self::Cron(cron) => Some(cron),
        }
    }

    /// When the schedule next fires after `now`: one interval on, or the
    /// cron expression's next fire time (the latest instant when it has
    /// none).
    pub fn next_after(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::Interval { secs } => after_secs(now, *secs),
            Self::Cron(cron) => cron.next_after(now).unwrap_or(DateTime::<Utc>::MAX_UTC),
        }
    }

    /// The schedule's next tick after the tick `tick` that is also after
    /// `now` (KTD-3): the next due time counts from the last tick, not from
    /// the end of a run, and ticks that passed meanwhile are skipped, never
    /// owed. An interval adds whole intervals to `tick`, so a late tick does
    /// not shift the ones after it; a cron expression fires at its own
    /// times.
    pub fn next_tick_after(&self, tick: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::Interval { secs } => {
                let secs = (*secs).max(1);
                let behind = u64::try_from((now - tick).num_seconds()).unwrap_or(0);
                let periods = (behind / secs).saturating_add(1);
                after_secs(tick, secs.saturating_mul(periods))
            }
            Self::Cron(cron) => cron
                .next_after(tick.max(now))
                .unwrap_or(DateTime::<Utc>::MAX_UTC),
        }
    }

    /// The first fire at or after `delay_secs` from `now`, and never before
    /// [`Self::next_after`]: an interval schedule waits exactly
    /// `delay_secs`, a cron schedule waits for its first fire time from
    /// then on. The backoff after failed runs uses it.
    pub fn first_fire_from(&self, now: DateTime<Utc>, delay_secs: u64) -> DateTime<Utc> {
        let next = self.next_after(now);
        match self {
            Self::Interval { .. } => after_secs(now, delay_secs).max(next),
            Self::Cron(cron) => {
                let earliest = after_secs(now, delay_secs);
                // Fires are on whole minutes: one second before is "at or
                // after" for the strict next fire.
                let from = earliest - chrono::Duration::seconds(1);
                cron.next_after(from)
                    .unwrap_or(DateTime::<Utc>::MAX_UTC)
                    .max(next)
            }
        }
    }

    /// Seconds from `now` to the next fire: the interval itself, or the gap
    /// to the cron expression's next fire time.
    pub fn period_secs(&self, now: DateTime<Utc>) -> u64 {
        match self {
            Self::Interval { secs } => *secs,
            Self::Cron(_) => {
                u64::try_from((self.next_after(now) - now).num_seconds()).unwrap_or(u64::MAX)
            }
        }
    }

    /// Refuses an interval outside [`MIN_INTERVAL_SECS`]..=[`MAX_INTERVAL_SECS`].
    /// A cron expression was checked when it was parsed.
    pub fn validate(&self) -> Result<()> {
        let Self::Interval { secs } = self else {
            return Ok(());
        };
        if *secs < MIN_INTERVAL_SECS {
            return Err(ObserverError::invalid(
                "interval",
                format!(
                    "{secs} seconds is too short: the interval must be at least {MIN_INTERVAL_SECS} seconds"
                ),
            ));
        }
        if *secs > MAX_INTERVAL_SECS {
            return Err(ObserverError::invalid(
                "interval",
                format!(
                    "{secs} seconds is too long: the interval must be at most {MAX_INTERVAL_SECS} seconds"
                ),
            ));
        }
        Ok(())
    }
}

/// One secret the worker hands to the script as an environment variable.
///
/// The control plane holds only the reference; the value comes from the
/// worker's secrets directory, one file per `name` (R20).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    /// Name of the secret in the worker's secrets directory (a file name).
    pub name: String,
    /// Environment variable the script reads it from.
    pub env: String,
}

/// Environment variables the worker sets itself, which a secret may not
/// shadow. Every `NARSOR_*` variable is reserved as well.
const RESERVED_ENVS: &[&str] = &["PATH", "HOME"];

impl SecretRef {
    /// Refuses an unsafe file name or an environment variable the worker
    /// owns.
    pub fn validate(&self) -> Result<()> {
        validate_name_like("secrets.name", &self.name, true)?;
        let env = self.env.as_bytes();
        let env_valid = !env.is_empty()
            && (env[0].is_ascii_uppercase() || env[0] == b'_')
            && env
                .iter()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_');
        if !env_valid {
            return Err(ObserverError::invalid(
                "secrets.env",
                format!(
                    "'{}' is not valid: use [A-Z_][A-Z0-9_]* for an environment variable",
                    self.env
                ),
            ));
        }
        if RESERVED_ENVS.contains(&self.env.as_str()) || self.env.starts_with("NARSOR_") {
            return Err(ObserverError::invalid(
                "secrets.env",
                format!("'{}' is reserved for the worker", self.env),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_may_not_shadow_a_worker_variable() {
        let secret = |env: &str| SecretRef {
            name: "jira-token".into(),
            env: env.into(),
        };
        assert!(secret("JIRA_TOKEN").validate().is_ok());
        for env in ["PATH", "HOME", "NARSOR_TOKEN", "lower", "1X", ""] {
            assert!(secret(env).validate().is_err(), "{env}");
        }
        let unsafe_name = SecretRef {
            name: "../token".into(),
            env: "TOKEN".into(),
        };
        assert!(unsafe_name.validate().is_err());
    }

    #[test]
    fn a_schedule_is_an_interval_or_a_cron_expression_never_both() {
        assert_eq!(
            ScheduleConfig::from_parts(Some(120), None).unwrap(),
            ScheduleConfig::Interval { secs: 120 }
        );
        let cron = ScheduleConfig::from_parts(None, Some("*/10 * * * *".into())).unwrap();
        assert_eq!(cron.cron().unwrap().as_str(), "*/10 * * * *");
        assert_eq!(cron.interval_secs(), None);
        for (interval, cron) in [
            (Some(120), Some("* * * * *".to_string())),
            (None, None),
            (Some(10), None),
            (Some(MAX_INTERVAL_SECS + 1), None),
            (None, Some("* * * * * *".to_string())),
        ] {
            assert!(
                ScheduleConfig::from_parts(interval, cron.clone()).is_err(),
                "{interval:?} {cron:?}"
            );
        }
    }

    #[test]
    fn the_backoff_of_a_cron_schedule_lands_on_a_fire_time() {
        use chrono::TimeZone;
        let at = |hour, minute| Utc.with_ymd_and_hms(2026, 11, 20, hour, minute, 0).unwrap();
        let cron = ScheduleConfig::from_parts(None, Some("*/10 * * * *".into())).unwrap();
        assert_eq!(cron.next_after(at(10, 0)), at(10, 10));
        assert_eq!(cron.period_secs(at(10, 5)), 300);
        // Twenty minutes of backoff from 10:05: the fire at 10:30.
        assert_eq!(cron.first_fire_from(at(10, 5), 20 * 60), at(10, 30));
        // A delay that ends on a fire time takes that fire.
        assert_eq!(cron.first_fire_from(at(10, 0), 20 * 60), at(10, 20));
        // Never before the next fire.
        assert_eq!(cron.first_fire_from(at(10, 5), 0), at(10, 10));
        let interval = ScheduleConfig::Interval { secs: 300 };
        assert_eq!(interval.first_fire_from(at(10, 0), 600), at(10, 10));
        assert_eq!(interval.period_secs(at(10, 0)), 300);
    }
}
