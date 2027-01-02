//! The state of the connection to the backend (R18, origin §4).
//!
//! The interface always opens, even when the server is unreachable, and keeps
//! showing what it last knew. What the operator must be able to tell at a
//! glance is whether that is live data or a memory:
//!
//! * `● live` — events are arriving;
//! * `◌ retrying (12s)` — the stream dropped and the next attempt is on its
//!   way; the countdown is real;
//! * `◌ Waking the instance… (5s)` — the gateway wakes a sleeping
//!   instance; the next attempt comes with the countdown;
//! * `✖ no connection` — no attempt is scheduled (the stream ended for good
//!   or was never up);
//! * `✖ not signed in: login missing` (or `login expired or revoked`,
//!   `token rejected`), `✖ not the owner of this instance`, `✖ no owner yet:
//!   claim code needed` — the server answers, but not to this identity
//!   ([`SignInCause`]); the sign-in window is the way out.
//!
//! While not live the data is grey and carries its age (`data from 40s ago`),
//! and anything that would change state is refused with a reason
//! ([`Connection::mutation_gate`]). Drafts and forms are not this module's
//! business: they stay.
//!
//! Like [`super::refresh::RefreshSchedule`] it is plain data over
//! [`Instant`]s handed in by the caller, so a test steps time without
//! sleeping.

use std::time::{Duration, Instant};

use ratatui::text::Span;

use super::style::{Role, Styles};
use crate::cli::task_text::short_age;

/// A token source that the person set and that the interface cannot
/// replace by a sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixedSource {
    /// `NARSOR_TOKEN`.
    Env,
    /// `--token-file` or `NARSOR_TOKEN_FILE`.
    File,
    /// `--token-command` or `NARSOR_TOKEN_COMMAND`.
    Command,
}

impl FixedSource {
    /// How the person set it.
    pub fn label(self) -> &'static str {
        match self {
            FixedSource::Env => "NARSOR_TOKEN",
            FixedSource::File => "--token-file/NARSOR_TOKEN_FILE",
            FixedSource::Command => "--token-command/NARSOR_TOKEN_COMMAND",
        }
    }
}

/// Where a token the server rejected came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenOrigin {
    /// The login store of `narsor-cli auth login` (or of the sign-in window).
    StoredLogin,
    /// A source the person set.
    Fixed(FixedSource),
}

/// Why the interface has no identity the server accepts as its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInCause {
    /// Nobody signed in to this server yet.
    LoginMissing,
    /// The stored login has expired or was revoked. The provider answers
    /// the same for both, so they are one cause.
    LoginExpired,
    /// The server refused the token.
    TokenRejected(TokenOrigin),
    /// Signed in, but another identity owns the instance.
    NotOwner,
    /// Signed in, and the instance has no owner yet.
    Unclaimed,
}

impl SignInCause {
    /// The words of the header, without the icon.
    pub fn text(self) -> String {
        match self {
            SignInCause::LoginMissing => "not signed in: login missing".to_string(),
            SignInCause::LoginExpired => "not signed in: login expired or revoked".to_string(),
            SignInCause::TokenRejected(TokenOrigin::StoredLogin) => {
                "not signed in: token rejected".to_string()
            }
            SignInCause::TokenRejected(TokenOrigin::Fixed(source)) => {
                format!("not signed in: token rejected ({})", source.label())
            }
            SignInCause::NotOwner => "not the owner of this instance".to_string(),
            SignInCause::Unclaimed => "no owner yet: claim code needed".to_string(),
        }
    }

    /// Whether a sign-in in the interface can help: a source the person set
    /// is theirs to change.
    pub fn offers_sign_in(self) -> bool {
        !matches!(self, SignInCause::TokenRejected(TokenOrigin::Fixed(_)))
    }
}

/// Where the connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Opened, nothing heard yet.
    Connecting,
    /// Events are arriving.
    Live,
    /// The stream dropped; the next attempt is due at `next_attempt`.
    Retrying {
        /// When the next attempt runs.
        next_attempt: Instant,
    },
    /// No attempt is scheduled.
    Disconnected,
    /// The gateway is waking the instance; the next attempt is at
    /// `next_attempt`.
    Waking {
        /// When the next attempt is made.
        next_attempt: Instant,
    },
    /// The server answers, but not to this identity; no attempt helps
    /// until the cause goes.
    SignedOut(SignInCause),
}

/// The connection indicator: an icon, a text and the role they are drawn in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusText {
    /// The icon: `●`, `◌` or `✖`.
    pub icon: &'static str,
    /// The words: `live`, `retrying (12s)`, `no connection`.
    pub text: String,
    /// The role it is drawn in.
    pub role: Role,
}

impl StatusText {
    /// The indicator as one styled span (`● live`).
    pub fn span(&self, styles: &Styles) -> Span<'static> {
        Span::styled(format!("{} {}", self.icon, self.text), styles.of(self.role))
    }
}

/// Why a mutation is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationBlocked {
    /// What the operator is told, in the notification.
    pub reason: String,
}

/// The connection to one backend.
#[derive(Debug, Clone)]
pub struct Connection {
    name: String,
    state: LinkState,
    /// When data last arrived, live or from a read.
    last_data: Option<Instant>,
}

impl Connection {
    /// A connection to the backend called `name` (the name from the
    /// configuration), just opened.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            state: LinkState::Connecting,
            last_data: None,
        }
    }

    /// The backend's name, for the header.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Replaces the name once the server has told its own (`capabilities`);
    /// the state and the age of the data are kept.
    pub fn rename(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    /// Where the connection stands.
    pub fn state(&self) -> LinkState {
        self.state
    }

    /// Whether data is live.
    pub fn is_live(&self) -> bool {
        self.state == LinkState::Live
    }

    /// Something arrived — an event or a read. The connection is live.
    pub fn on_data(&mut self, now: Instant) {
        self.state = LinkState::Live;
        self.last_data = Some(now);
    }

    /// The stream or a read failed. With `retry_in` the next attempt is
    /// scheduled; without it nothing is, and the connection is down.
    pub fn on_failure(&mut self, now: Instant, retry_in: Option<Duration>) {
        self.state = match retry_in {
            Some(delay) => LinkState::Retrying {
                next_attempt: now + delay,
            },
            None => LinkState::Disconnected,
        };
    }

    /// The gateway answered that it is waking the instance; the next
    /// attempt is in `retry_in`.
    pub fn on_waking(&mut self, now: Instant, retry_in: Duration) {
        self.state = LinkState::Waking {
            next_attempt: now + retry_in,
        };
    }

    /// The server refused the identity for `cause`.
    pub fn on_signed_out(&mut self, cause: SignInCause) {
        self.state = LinkState::SignedOut(cause);
    }

    /// A sign-in ended well: the next read says whether the server answers.
    pub fn on_signed_in(&mut self) {
        self.state = LinkState::Connecting;
    }

    /// Why the identity is refused, while it is.
    pub fn signed_out(&self) -> Option<SignInCause> {
        match self.state {
            LinkState::SignedOut(cause) => Some(cause),
            _ => None,
        }
    }

    /// How old the data is. `None` when nothing ever arrived.
    pub fn data_age(&self, now: Instant) -> Option<Duration> {
        self.last_data
            .map(|last| now.saturating_duration_since(last))
    }

    /// The age as the operator reads it: `data from 40s ago`. `None` while
    /// live, or when there is no data to be old.
    pub fn age_label(&self, now: Instant) -> Option<String> {
        if self.is_live() {
            return None;
        }
        self.data_age(now).map(|age| {
            format!(
                "data from {} ago",
                short_age(i64::try_from(age.as_secs()).unwrap_or(i64::MAX))
            )
        })
    }

    /// Whether the data on screen should be drawn grey: it is not live and
    /// there is some.
    pub fn is_stale(&self) -> bool {
        !self.is_live() && self.last_data.is_some()
    }

    /// The indicator for the header.
    pub fn status(&self, now: Instant) -> StatusText {
        match self.state {
            LinkState::Live => StatusText {
                icon: "●",
                text: "live".to_string(),
                role: Role::Live,
            },
            LinkState::Connecting => StatusText {
                icon: "◌",
                text: format!("connecting to {}", self.name),
                role: Role::Attention,
            },
            LinkState::Retrying { next_attempt } => StatusText {
                icon: "◌",
                text: format!("retrying ({}s)", seconds_left(next_attempt, now)),
                role: Role::Attention,
            },
            LinkState::Waking { next_attempt } => StatusText {
                icon: "◌",
                text: format!(
                    "Waking the instance… ({}s)",
                    seconds_left(next_attempt, now)
                ),
                role: Role::Attention,
            },
            LinkState::Disconnected => StatusText {
                icon: "✖",
                text: "no connection".to_string(),
                role: Role::Problem,
            },
            LinkState::SignedOut(cause) => StatusText {
                icon: "✖",
                text: cause.text(),
                role: Role::Problem,
            },
        }
    }

    /// Whether an action that changes state may run now. Refused, with the
    /// reason, while the connection is not live.
    pub fn mutation_gate(&self, now: Instant) -> Result<(), MutationBlocked> {
        if self.is_live() {
            return Ok(());
        }
        if let LinkState::SignedOut(cause) = self.state {
            return Err(MutationBlocked {
                reason: format!("{}: an action that changes state is blocked", cause.text()),
            });
        }
        let state = match self.state {
            LinkState::Connecting => "connecting to the backend",
            LinkState::Retrying { .. } => "retrying the connection",
            LinkState::Waking { .. } => "waking the instance",
            LinkState::Disconnected | LinkState::Live | LinkState::SignedOut(_) => "no connection",
        };
        let reason = match self.age_label(now) {
            Some(age) => format!("{state} ({age}): an action that changes state is blocked"),
            None => format!("{state}: an action that changes state is blocked"),
        };
        Err(MutationBlocked { reason })
    }
}

/// Whole seconds until `at`, rounded up so the countdown never shows `0s`
/// while the attempt is still ahead.
fn seconds_left(at: Instant, now: Instant) -> u64 {
    let left = at.saturating_duration_since(now);
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_out_names_its_cause_and_blocks_mutations() {
        let rejected = |source| SignInCause::TokenRejected(TokenOrigin::Fixed(source));
        let cases = [
            (SignInCause::LoginMissing, "not signed in: login missing"),
            (
                SignInCause::LoginExpired,
                "not signed in: login expired or revoked",
            ),
            (
                SignInCause::TokenRejected(TokenOrigin::StoredLogin),
                "not signed in: token rejected",
            ),
            (
                rejected(FixedSource::Env),
                "not signed in: token rejected (NARSOR_TOKEN)",
            ),
            (
                rejected(FixedSource::File),
                "not signed in: token rejected (--token-file/NARSOR_TOKEN_FILE)",
            ),
            (
                rejected(FixedSource::Command),
                "not signed in: token rejected (--token-command/NARSOR_TOKEN_COMMAND)",
            ),
            (SignInCause::NotOwner, "not the owner of this instance"),
            (SignInCause::Unclaimed, "no owner yet: claim code needed"),
        ];
        let now = Instant::now();
        for (cause, text) in cases {
            let mut connection = Connection::new("alice");
            connection.on_data(now);

            connection.on_signed_out(cause);

            let status = connection.status(now);
            assert_eq!((status.icon, status.text.as_str()), ("✖", text));
            assert_eq!(status.role, Role::Problem);
            assert_eq!(
                connection.mutation_gate(now).unwrap_err().reason,
                format!("{text}: an action that changes state is blocked")
            );
        }
    }

    #[test]
    fn waking_shows_its_own_status_and_countdown() {
        let now = Instant::now();
        let mut connection = Connection::new("alice");
        connection.on_data(now);

        connection.on_waking(now, Duration::from_secs(5));

        let status = connection.status(now);
        assert_eq!(status.icon, "◌");
        assert_eq!(status.text, "Waking the instance… (5s)");
        assert_eq!(status.role, Role::Attention);
        let blocked = connection.mutation_gate(now).unwrap_err();
        assert!(
            blocked.reason.starts_with("waking the instance"),
            "{}",
            blocked.reason
        );
    }
}
