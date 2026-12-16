//! The logins in progress. They live in memory only: a restart ends them and
//! touches no stored login.
//!
//! A login is found by the `S256` challenge of the program that started it,
//! so only the holder of the verifier can redeem — or use up — its one-time
//! code. Every method takes the time, so the rules are tested without waits.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use narsor_protocol::api::GatewayLoginRedirect;
use narsor_shared::pkce;

/// How long the user may take to sign in.
pub const SIGN_IN_LIFETIME: Duration = Duration::from_secs(600);
/// How long a one-time code is good for.
pub const CODE_LIFETIME: Duration = Duration::from_secs(300);
/// The most logins kept: anyone who reaches the gateway can start one.
const MAX_LOGINS: usize = 4096;
/// How often one login URL may be opened.
const MAX_ATTEMPTS: usize = 5;
/// The wrong code that ends a login.
const MAX_WRONG_CODES: u32 = 5;
/// The alphabet (RFC 8628 6.1) and length of a typed code: 34.5 bits.
const TYPED_ALPHABET: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ";
const TYPED_LENGTH: usize = 8;

/// The tokens of one user. `Debug` shows none.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Seconds the access token still lives, when the provider says so.
    pub expires_in: Option<i64>,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("refreshable", &self.refresh_token.is_some())
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

/// One opening of a login URL: what the provider gets and the browser keeps.
#[derive(Clone)]
pub struct Attempt {
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    /// The cookie that binds the callback to this browser.
    pub cookie: String,
}

/// A callback that passed the `state` and cookie checks.
pub struct Callback {
    challenge: String,
    id: String,
    pub nonce: String,
    pub verifier: String,
    /// The program's loopback address, or the code page.
    pub redirect: Option<GatewayLoginRedirect>,
}

/// Why a code gave no tokens.
#[derive(Debug, PartialEq, Eq)]
pub enum RedeemError {
    /// Wrong, but the login goes on.
    WrongCode,
    /// No such login: never started, redeemed, expired or given up.
    Ended,
}

struct Ready {
    code: String,
    tokens: Tokens,
    at: Instant,
}

struct Login {
    id: String,
    started: Instant,
    redirect: Option<GatewayLoginRedirect>,
    openings: usize,
    attempts: Vec<Attempt>,
    ready: Option<Ready>,
    wrong_codes: u32,
}

impl Login {
    fn live(&self, now: Instant) -> bool {
        match &self.ready {
            Some(ready) => now.duration_since(ready.at) < CODE_LIFETIME,
            None => now.duration_since(self.started) < SIGN_IN_LIFETIME,
        }
    }
}

/// The logins in progress, by the challenge of their program.
pub struct Logins {
    logins: Mutex<HashMap<String, Login>>,
    capacity: usize,
}

impl Default for Logins {
    fn default() -> Self {
        Self::with_capacity(MAX_LOGINS)
    }
}

impl Logins {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            logins: Mutex::default(),
            capacity,
        }
    }

    /// The live logins.
    fn live(&self, now: Instant) -> MutexGuard<'_, HashMap<String, Login>> {
        let mut logins = self
            .logins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        logins.retain(|_, login| login.live(now));
        logins
    }

    /// Starts a login and returns the id in its URL. `None`: the challenge is
    /// in use, or every place is taken by a login that waits for its code.
    pub fn start(
        &self,
        challenge: String,
        redirect: Option<GatewayLoginRedirect>,
        now: Instant,
    ) -> Option<String> {
        let mut logins = self.live(now);
        if logins.contains_key(&challenge) {
            return None;
        }
        if logins.len() >= self.capacity {
            // An unopened login is the cheapest to lose, then the oldest.
            let oldest = logins
                .iter()
                .filter(|(_, login)| login.ready.is_none())
                .min_by_key(|(_, login)| (login.openings > 0, login.started))
                .map(|(challenge, _)| challenge.clone())?;
            logins.remove(&oldest);
        }
        let id = pkce::random_token();
        logins.insert(
            challenge,
            Login {
                id: id.clone(),
                started: now,
                redirect,
                openings: 0,
                attempts: Vec::new(),
                ready: None,
                wrong_codes: 0,
            },
        );
        Some(id)
    }

    /// A browser opens the login URL of `id`.
    pub fn open(&self, id: &str, now: Instant) -> Option<Attempt> {
        let mut logins = self.live(now);
        let login = logins
            .values_mut()
            .find(|login| login.id == id && login.ready.is_none())?;
        if login.openings >= MAX_ATTEMPTS {
            return None;
        }
        login.openings += 1;
        let attempt = Attempt {
            state: pkce::random_token(),
            nonce: pkce::random_token(),
            verifier: pkce::random_token(),
            cookie: pkce::random_token(),
        };
        login.attempts.push(attempt.clone());
        Some(attempt)
    }

    /// The provider sent a browser back: takes the attempt of `state`, once,
    /// when `cookie` is the one its browser got. A mismatch changes nothing.
    pub fn callback(&self, state: &str, cookie: &str, now: Instant) -> Option<Callback> {
        let mut logins = self.live(now);
        let (challenge, login, index) = logins.iter_mut().find_map(|(challenge, login)| {
            let index = login.attempts.iter().position(|a| a.state == state)?;
            Some((challenge, login, index))
        })?;
        if login.ready.is_some() || login.attempts[index].cookie != cookie {
            return None;
        }
        let attempt = login.attempts.remove(index);
        Some(Callback {
            challenge: challenge.clone(),
            id: login.id.clone(),
            nonce: attempt.nonce,
            verifier: attempt.verifier,
            redirect: login.redirect.clone(),
        })
    }

    /// The user signed in: keeps `tokens` for the one-time code it returns.
    /// `None` when the login ended or another browser finished it first.
    pub fn finish(&self, callback: &Callback, tokens: Tokens, now: Instant) -> Option<String> {
        let mut logins = self.live(now);
        let login = logins
            .get_mut(&callback.challenge)
            .filter(|login| login.id == callback.id && login.ready.is_none())?;
        let code = if login.redirect.is_some() {
            pkce::random_token()
        } else {
            typed_code()
        };
        login.ready = Some(Ready {
            code: code.clone(),
            tokens,
            at: now,
        });
        Some(code)
    }

    /// The sign-in failed: the login ends, unless another browser finished it.
    pub fn fail(&self, callback: &Callback, now: Instant) {
        let mut logins = self.live(now);
        if logins
            .get(&callback.challenge)
            .is_some_and(|login| login.id == callback.id && login.ready.is_none())
        {
            logins.remove(&callback.challenge);
        }
    }

    /// The tokens of the login that `verifier` started, for its `code`. They
    /// are handed out once; too many wrong codes (a code sent before the
    /// sign-in is one) end the login.
    pub fn redeem(&self, verifier: &str, code: &str, now: Instant) -> Result<Tokens, RedeemError> {
        let mut logins = self.live(now);
        let challenge = pkce::challenge(verifier);
        let login = logins.get_mut(&challenge).ok_or(RedeemError::Ended)?;
        let right = login.ready.as_ref().is_some_and(|ready| {
            if login.redirect.is_some() {
                ready.code == code
            } else {
                ready.code == normalized(code)
            }
        });
        if !right {
            login.wrong_codes += 1;
            if login.wrong_codes < MAX_WRONG_CODES {
                return Err(RedeemError::WrongCode);
            }
            logins.remove(&challenge);
            return Err(RedeemError::Ended);
        }
        let ready = logins
            .remove(&challenge)
            .and_then(|login| login.ready)
            .ok_or(RedeemError::Ended)?;
        let waited = i64::try_from(now.duration_since(ready.at).as_secs()).unwrap_or(i64::MAX);
        Ok(Tokens {
            expires_in: ready
                .tokens
                .expires_in
                .map(|seconds| seconds.saturating_sub(waited).max(0)),
            ..ready.tokens
        })
    }
}

fn typed_code() -> String {
    (0..TYPED_LENGTH)
        .map(|_| char::from(TYPED_ALPHABET[rand::random_range(0..TYPED_ALPHABET.len())]))
        .collect()
}

/// A typed code as it was made: upper case, without dashes and spaces.
fn normalized(code: &str) -> String {
    code.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '-')
        .map(|ch| ch.to_ascii_uppercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERIFIER: &str = "the-verifier-of-the-program";

    fn tokens() -> Tokens {
        Tokens {
            access_token: "at".to_string(),
            refresh_token: Some("rt".to_string()),
            expires_in: Some(3600),
        }
    }

    fn loopback() -> Option<GatewayLoginRedirect> {
        Some(GatewayLoginRedirect {
            uri: "http://127.0.0.1:1/callback".to_string(),
            state: "s".to_string(),
        })
    }

    /// A finished login of [`VERIFIER`] and its code.
    fn ready(logins: &Logins, redirect: Option<GatewayLoginRedirect>, now: Instant) -> String {
        let id = logins
            .start(pkce::challenge(VERIFIER), redirect, now)
            .unwrap();
        let attempt = logins.open(&id, now).unwrap();
        let callback = logins
            .callback(&attempt.state, &attempt.cookie, now)
            .unwrap();
        logins.finish(&callback, tokens(), now).unwrap()
    }

    #[test]
    fn a_code_works_once_in_time_and_only_for_the_program_that_started() {
        let now = Instant::now();
        let logins = Logins::default();
        let code = ready(&logins, loopback(), now);
        assert_eq!(
            logins.redeem("another-verifier", &code, now),
            Err(RedeemError::Ended)
        );
        // The tokens waited 100 s for their code.
        let later = now + Duration::from_secs(100);
        let redeemed = logins.redeem(VERIFIER, &code, later).unwrap();
        assert_eq!(redeemed.expires_in, Some(3500));
        assert_eq!(redeemed.access_token, "at");
        assert_eq!(
            logins.redeem(VERIFIER, &code, later),
            Err(RedeemError::Ended)
        );

        let code = ready(&logins, loopback(), now);
        assert_eq!(
            logins.redeem(VERIFIER, &code, now + CODE_LIFETIME),
            Err(RedeemError::Ended)
        );
    }

    #[test]
    fn a_typed_code_forgives_its_form_but_not_five_mistakes() {
        let now = Instant::now();
        let logins = Logins::default();
        let code = ready(&logins, None, now);
        let typed = format!(" {}-{} ", &code[..4], &code[4..]).to_lowercase();
        assert!(logins.redeem(VERIFIER, &typed, now).is_ok());

        let code = ready(&logins, None, now);
        for _ in 1..MAX_WRONG_CODES {
            assert_eq!(
                logins.redeem(VERIFIER, "AAAA-AAAA", now),
                Err(RedeemError::WrongCode)
            );
        }
        assert_eq!(
            logins.redeem(VERIFIER, "AAAA-AAAA", now),
            Err(RedeemError::Ended)
        );
        assert_eq!(logins.redeem(VERIFIER, &code, now), Err(RedeemError::Ended));
    }

    #[test]
    fn a_callback_needs_the_browser_that_opened_the_login() {
        let now = Instant::now();
        let logins = Logins::default();
        let id = logins.start(pkce::challenge(VERIFIER), None, now).unwrap();
        let first = logins.open(&id, now).unwrap();
        let second = logins.open(&id, now).unwrap();
        assert!(logins.callback(&first.state, &second.cookie, now).is_none());

        let winner = logins.callback(&second.state, &second.cookie, now).unwrap();
        let loser = logins.callback(&first.state, &first.cookie, now).unwrap();
        assert!(logins.callback(&first.state, &first.cookie, now).is_none());
        let code = logins.finish(&winner, tokens(), now).unwrap();
        // The slower browser neither replaces nor ends the finished login.
        assert!(logins.finish(&loser, tokens(), now).is_none());
        logins.fail(&loser, now);
        assert!(logins.redeem(VERIFIER, &code, now).is_ok());
    }

    #[test]
    fn a_full_gateway_gives_up_unopened_logins_first_and_finished_ones_never() {
        let now = Instant::now();
        let at = |seconds| now + Duration::from_secs(seconds);
        let logins = Logins::with_capacity(3);
        let code = ready(&logins, loopback(), now);
        let opened = logins.start("opened".to_string(), None, at(1)).unwrap();
        logins.open(&opened, at(1)).unwrap();
        let unopened = logins.start("unopened".to_string(), None, at(2)).unwrap();

        let third = logins.start("third".to_string(), None, at(3)).unwrap();
        assert!(logins.open(&unopened, at(3)).is_none());
        assert!(logins.open(&opened, at(3)).is_some());
        logins.open(&third, at(3)).unwrap();
        logins.start("fourth".to_string(), None, at(4)).unwrap();
        assert!(logins.open(&opened, at(4)).is_none());
        assert!(logins.redeem(VERIFIER, &code, at(4)).is_ok());
    }
}
