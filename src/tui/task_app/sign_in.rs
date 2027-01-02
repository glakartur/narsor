//! Signing in from the interface.
//!
//! A remote server refuses a request for one of the causes of
//! [`SignInCause`]: nobody signed in, the login expired or was revoked, the
//! token was rejected, or the identity is not the owner. [`classify`] turns
//! a failed call into that cause, from the error and where the token comes
//! from ([`CredentialSource`]). The header then says `not signed in: …`
//! in place of `no connection`, and the actions that change state are
//! blocked with that reason.
//!
//! # The sign-in window
//!
//! When the login is missing at start, or is lost while the interface is
//! open, the sign-in window opens over whatever is on the screen; the view,
//! its forms and drafts stay under it. It opens by itself once per loss:
//! after `Esc` the header keeps saying not signed in and `L` opens it again.
//! A rejected token of the stored login does not open it by itself (a new
//! sign-in usually gets the same refusal), and a source the person set
//! (`NARSOR_TOKEN`, a token file or command) never offers one.
//!
//! The window runs the login of `narsor-cli auth login`
//! ([`remote::login_with_prompt`]) as a job of its own, with the
//! configuration that the instance publishes: the browser (the address is
//! shown too), the device code (address and code), or the gateway's page
//! with a field for the code it shows. The job talks to the window over a
//! channel: each notice of the login, the gateway's question for the code,
//! and its end arrive as [`Outcome`]s, which the loop applies like the
//! outcome of any other job ([`TaskApp::next_event`]). `Esc` aborts the job,
//! which ends the loopback listener and the device polling with it.
//!
//! After the sign-in the window is also the claim step: an instance without
//! an owner asks for the claim code, and a person who does not own the
//! instance is told so and can sign in again or quit. The same happens when
//! the check of the owner at start ([`TaskApp::start_owner_check`]) finds
//! either. After that the reads start again, with the same client: it reads
//! the login store's file on every request.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::future::BoxFuture;
use tokio::sync::{mpsc, oneshot};

use super::background::Outcome;
use super::notify::Severity;
use super::{failure_reason, Request, TaskApp};
use crate::api::login::{self, FlowEnvironment};
use crate::api::{ApiClient, ClientError, TokenSource};
use crate::cli::remote::{
    self, ClaimAnswer, CodeSource, LoginOptions, LoginSummary, NextStep, SignInError,
};
use crate::cli::sign_in_text::SignInNotice;
use crate::domain::without_unsafe_chars;
use crate::tui::connection::{FixedSource, SignInCause, TokenOrigin};
use crate::tui::form::buffer::TextBuffer;
use crate::tui::style::{Role, Styles};

/// The server and login store that a sign-in writes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInTarget {
    /// The server's base URL.
    pub server: String,
    /// The directory of the login store.
    pub login_dir: PathBuf,
}

/// Where the interface's token comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// The login store: a sign-in in the interface can replace the login.
    Login(SignInTarget),
    /// A source the person set; only they can change it.
    Fixed(FixedSource),
    /// The trusted local daemon: there is nobody to sign in as.
    Daemon,
}

/// The client of the interface for the remote `server`, and where its token
/// comes from: `token` (a source the person set) when given, else the login
/// store's file of `server` in `login_dir`, even when nobody signed in yet.
/// The first request then fails as a missing login, and the same client
/// works once a sign-in wrote the file. The error is a sentence for the
/// person.
pub fn remote_client(
    server: &str,
    token: Option<TokenSource>,
    login_dir: Option<&Path>,
) -> Result<(ApiClient, CredentialSource), String> {
    let (token, source) = match token {
        Some(token) => {
            let source = match &token {
                TokenSource::Static(_) => CredentialSource::Fixed(FixedSource::Env),
                TokenSource::File(_) => CredentialSource::Fixed(FixedSource::File),
                TokenSource::Command(_) => CredentialSource::Fixed(FixedSource::Command),
                TokenSource::Login(_) => login_source(server, login_dir)?,
            };
            (token, source)
        }
        None => {
            let source = login_source(server, login_dir)?;
            let CredentialSource::Login(target) = &source else {
                unreachable!("login_source gives the login store");
            };
            let path =
                login::login_path(&target.login_dir, server).map_err(|error| error.to_string())?;
            (TokenSource::Login(path), source)
        }
    };
    let client = ApiClient::remote(server, token).map_err(|error| error.to_string())?;
    Ok((client, source))
}

/// The login store of `server`; without a directory for it there is no
/// way to sign in, and the interface says what the commands say.
fn login_source(server: &str, login_dir: Option<&Path>) -> Result<CredentialSource, String> {
    let login_dir = login_dir.ok_or_else(|| crate::api::no_token_message(server))?;
    Ok(CredentialSource::Login(SignInTarget {
        server: server.to_string(),
        login_dir: login_dir.to_path_buf(),
    }))
}

/// The cause of a failed call, when it is one of the sign-in's; `None`
/// leaves the failure to the connection's usual handling. `current` is
/// the cause the header shows now: a `403` keeps an owner cause on screen.
pub fn classify(
    error: &ClientError,
    source: &CredentialSource,
    current: Option<SignInCause>,
) -> Option<SignInCause> {
    match (error, source) {
        (_, CredentialSource::Daemon) => None,
        (ClientError::LoginNeeded { missing: true, .. }, CredentialSource::Login(_)) => {
            Some(SignInCause::LoginMissing)
        }
        (ClientError::LoginNeeded { missing: false, .. }, CredentialSource::Login(_)) => {
            Some(SignInCause::LoginExpired)
        }
        // After a `401` the client refreshes a stored login; a `401` that
        // still comes is a fresh token the server refuses.
        (ClientError::Unauthorized, CredentialSource::Login(_)) => {
            Some(SignInCause::TokenRejected(TokenOrigin::StoredLogin))
        }
        (ClientError::Unauthorized, CredentialSource::Fixed(source)) => {
            Some(SignInCause::TokenRejected(TokenOrigin::Fixed(*source)))
        }
        // The owner gate keeps refusing while the identity is not the owner.
        (ClientError::Forbidden, _) => {
            current.filter(|cause| matches!(cause, SignInCause::NotOwner | SignInCause::Unclaimed))
        }
        _ => None,
    }
}

/// What a person who does not own the instance is told.
pub const NOT_OWNER: &str = "You do not own this instance.";

/// What the window says after a wrong code of the gateway's page.
pub const WRONG_GATEWAY_CODE: &str =
    "This is not the code. Compare it with the page and try again.";

/// What the window says after a refused claim code.
pub const WRONG_CLAIM_CODE: &str = "This is not the claim code. Try again.";

/// What the window says after `Esc` on the claim code.
pub const NOT_CLAIMED: &str = "Not claimed.";

/// Where the sign-in stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The sign-in is offered; `Enter` starts it.
    Offer,
    /// The login runs and has nothing to show yet.
    Starting,
    /// The browser was asked to open `url`; the login waits for it.
    Browser {
        url: String,
        /// Whether `d` starts again with a code: the issuer's device code,
        /// or the typed code of the gateway.
        device_offered: bool,
        /// Whether the address is the gateway's.
        gateway: bool,
    },
    /// The device code: open `uri` and enter `code`.
    Device {
        uri: String,
        complete: Option<String>,
        code: String,
    },
    /// The gateway's page shows a code to type into the field.
    GatewayCode { url: String, again: bool },
    /// The sign-in failed with `message`; `Enter` tries again.
    Failed {
        message: String,
        /// The server publishes no login configuration: `Enter` checks
        /// again instead of starting a login that cannot start.
        not_published: bool,
    },
    /// Signed in to an instance without an owner: the claim code field.
    Claim {
        /// What the last answer said, when it was no success.
        note: Option<String>,
        /// Whether a code is on its way.
        sending: bool,
    },
    /// Signed in as somebody who does not own the instance.
    NotOwner {
        /// What the server said about the owner.
        lines: Vec<String>,
        /// Whether the instance has no owner and the claim can be tried
        /// again.
        can_claim: bool,
    },
}

/// The sign-in window.
#[derive(Debug)]
pub struct SignInScreen {
    phase: Phase,
    /// The code typed into the field of the gateway or the claim.
    field: TextBuffer,
    /// Where the gateway's question for the code waits for its answer.
    answer: Option<oneshot::Sender<Option<String>>>,
}

impl SignInScreen {
    fn new(phase: Phase) -> Self {
        Self {
            phase,
            field: TextBuffer::default(),
            answer: None,
        }
    }

    /// Where the sign-in stands.
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The text of the code field.
    pub fn field(&self) -> &str {
        self.field.value()
    }

    /// Whether the keys go into a text field.
    pub fn takes_text(&self) -> bool {
        matches!(
            self.phase,
            Phase::GatewayCode { .. } | Phase::Claim { sending: false, .. }
        )
    }

    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.field = TextBuffer::default();
    }

    /// The lines of the window; `server` is the server signed in to, `cause`
    /// what the header says.
    pub fn lines(&self, server: &str, cause: Option<SignInCause>) -> Vec<String> {
        let clean = |text: &str| without_unsafe_chars(text);
        match &self.phase {
            Phase::Offer => {
                let mut lines = Vec::new();
                if let Some(cause) = cause {
                    lines.push(format!("{}.", capitalized(&cause.text())));
                }
                lines.push(format!("Sign in to {} to go on.", clean(server)));
                lines
            }
            Phase::Starting => vec!["Signing in…".to_string()],
            Phase::Browser { url, .. } => vec![
                "Open this address in a browser to sign in:".to_string(),
                clean(url),
                String::new(),
                "The browser was asked to open it. Waiting for the sign-in…".to_string(),
            ],
            Phase::Device {
                uri,
                complete,
                code,
            } => {
                let mut lines = vec![
                    format!("Open {} and enter the code:", clean(uri)),
                    clean(code),
                ];
                if let Some(complete) = complete {
                    lines.push(format!("Or open {}", clean(complete)));
                }
                lines.push(String::new());
                lines.push("Waiting for the sign-in…".to_string());
                lines
            }
            Phase::GatewayCode { url, again } => {
                let mut lines = vec![
                    "Open this address in any browser to sign in:".to_string(),
                    clean(url),
                    "Then enter the code that the page shows. Enter only a code of this login, \
                     and send it to nobody."
                        .to_string(),
                ];
                if *again {
                    lines.push(WRONG_GATEWAY_CODE.to_string());
                }
                lines.push(format!("Code from the page: {}", clean(self.field.value())));
                lines
            }
            Phase::Failed { message, .. } => vec![clean(message)],
            Phase::Claim { note, sending } => {
                let mut lines = vec![
                    "This instance has no owner yet. Enter the claim code that the \
                     administrator gave you."
                        .to_string(),
                ];
                if let Some(note) = note {
                    lines.push(clean(note));
                }
                let mask = "•".repeat(self.field.value().chars().count());
                lines.push(format!("Claim code: {mask}"));
                if *sending {
                    lines.push("Sending the claim code…".to_string());
                }
                lines
            }
            Phase::NotOwner { lines: told, .. } => {
                let mut lines = vec![NOT_OWNER.to_string()];
                lines.extend(told.iter().map(|line| clean(line)));
                lines
            }
        }
    }

    /// The keys of the window now, for the bar: only these act.
    pub fn hints(&self, can_sign_in: bool) -> Vec<(String, &'static str)> {
        let key = |text: &str| text.to_string();
        let mut hints = Vec::new();
        match &self.phase {
            Phase::Offer => hints.push((key("Enter"), "sign in")),
            Phase::Starting | Phase::Device { .. } => {}
            Phase::Browser {
                device_offered: true,
                gateway: false,
                ..
            } => hints.push((key("d"), "use a device code")),
            Phase::Browser {
                device_offered: true,
                gateway: true,
                ..
            } => hints.push((key("d"), "enter a code instead")),
            Phase::Browser { .. } => {}
            Phase::GatewayCode { .. } => hints.push((key("Enter"), "send the code")),
            Phase::Failed {
                not_published: true,
                ..
            } => hints.push((key("Enter"), "check again")),
            Phase::Failed { .. } => hints.push((key("Enter"), "try again")),
            Phase::Claim { .. } => hints.push((key("Enter"), "claim")),
            Phase::NotOwner { can_claim, .. } => {
                if *can_claim {
                    hints.push((key("c"), "enter the claim code"));
                }
                if can_sign_in {
                    hints.push((key("Enter"), "sign in again"));
                }
            }
        }
        let cancel = match self.phase {
            Phase::Claim { .. } => "skip",
            _ => "close",
        };
        hints.push((key("Esc"), cancel));
        if !self.takes_text() {
            hints.push((key("q"), "quit"));
        }
        hints
    }
}

/// `text` with its first letter in capitals.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What the application keeps of the sign-in: the window, the job and the
/// channel it answers on.
pub struct SignIn {
    screen: Option<SignInScreen>,
    job: Option<tokio::task::AbortHandle>,
    /// Which job the outcomes on the channel must come from: an aborted
    /// job's late outcome is dropped.
    generation: u64,
    /// `Esc` closed the window since the login was lost: it does not open
    /// by itself again until the next loss.
    dismissed: bool,
    events: mpsc::UnboundedSender<Outcome>,
    incoming: mpsc::UnboundedReceiver<Outcome>,
    environment: FlowEnvironment,
    opener: Arc<dyn Fn(&str) + Send + Sync>,
}

impl Default for SignIn {
    fn default() -> Self {
        let (events, incoming) = mpsc::unbounded_channel();
        Self {
            screen: None,
            job: None,
            generation: 0,
            dismissed: false,
            events,
            incoming,
            environment: FlowEnvironment::from_process(),
            opener: Arc::new(remote::open_browser),
        }
    }
}

impl Drop for SignIn {
    fn drop(&mut self) {
        self.abort();
    }
}

impl SignIn {
    /// What the jobs of the sign-in send.
    pub(super) fn incoming(&mut self) -> &mut mpsc::UnboundedReceiver<Outcome> {
        &mut self.incoming
    }

    fn abort(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
        self.generation += 1;
    }
}

/// The gateway's question for the code, asked in the window.
struct WindowPrompt {
    events: mpsc::UnboundedSender<Outcome>,
    generation: u64,
}

impl login::CodePrompt for WindowPrompt {
    fn ask(&mut self, login_url: &str, again: bool) -> BoxFuture<'_, Option<String>> {
        let (reply, answer) = oneshot::channel();
        let (url, generation) = (login_url.to_string(), self.generation);
        let _ = self.events.send(Outcome::new(move |app: &mut TaskApp| {
            app.on_code_request(generation, url, again, reply)
        }));
        Box::pin(async move { answer.await.ok().flatten() })
    }
}

impl TaskApp {
    /// The login's place and environment for a test: the flow is chosen
    /// for `environment`, and `opener` plays the browser.
    pub fn with_sign_in_environment(
        mut self,
        environment: FlowEnvironment,
        opener: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        self.sign_in.environment = environment;
        self.sign_in.opener = Arc::new(opener);
        self
    }

    /// The sign-in window, while it is shown.
    pub fn sign_in_screen(&self) -> Option<&SignInScreen> {
        self.sign_in.screen.as_ref()
    }

    /// The server a sign-in signs in to; `None` when the token does not come
    /// from the login store.
    fn sign_in_target(&self) -> Option<&SignInTarget> {
        match &self.credential {
            CredentialSource::Login(target) => Some(target),
            _ => None,
        }
    }

    /// The keys of the window for the bar, while it is shown.
    pub fn sign_in_hints(&self) -> Option<Vec<(String, &'static str)>> {
        let can_sign_in = self.sign_in_target().is_some();
        self.sign_in_screen()
            .map(|screen| screen.hints(can_sign_in))
    }

    /// Whether the bar offers `L`: the window is closed and a sign-in can
    /// help.
    pub fn sign_in_offered(&self) -> bool {
        self.sign_in.screen.is_none()
            && self.sign_in_target().is_some()
            && self.connection.signed_out().is_some()
    }

    /// What comes next from a job of the sign-in; what a test waits on.
    pub async fn next_sign_in_outcome(&mut self) -> Option<Outcome> {
        self.sign_in.incoming.recv().await
    }

    /// The header went to `cause` from `previous`: the window opens by
    /// itself once per loss of the login.
    pub(super) fn on_signed_out(&mut self, previous: Option<SignInCause>, cause: SignInCause) {
        if previous.is_some() || self.sign_in_target().is_none() {
            return;
        }
        self.sign_in.dismissed = false;
        if matches!(cause, SignInCause::LoginMissing | SignInCause::LoginExpired)
            && self.sign_in.screen.is_none()
        {
            self.sign_in.screen = Some(SignInScreen::new(Phase::Offer));
        }
    }

    /// `L`: opens the window where a sign-in can help, or says why a source
    /// the person set cannot be replaced.
    pub(super) fn open_sign_in(&mut self) {
        match &self.credential {
            CredentialSource::Login(_) => {
                if self.sign_in.screen.is_none() {
                    self.sign_in.screen = Some(SignInScreen::new(Phase::Offer));
                }
            }
            CredentialSource::Fixed(source) => {
                let text = format!(
                    "the token comes from {}: change it there, the interface cannot sign in \
                     over it",
                    source.label()
                );
                self.notify(Severity::Warning, text);
            }
            // The trusted local daemon has nobody to sign in as: the key does
            // nothing there, as before it had a meaning.
            CredentialSource::Daemon => {}
        }
    }

    /// Closes the window and stops its job; the header stays as it is.
    fn dismiss_sign_in(&mut self) {
        self.sign_in.abort();
        self.sign_in.screen = None;
        self.sign_in.dismissed = true;
    }

    fn screen_mut(&mut self) -> Option<&mut SignInScreen> {
        self.sign_in.screen.as_mut()
    }

    fn show_phase(&mut self, phase: Phase) {
        match self.screen_mut() {
            Some(screen) => screen.set_phase(phase),
            None => self.sign_in.screen = Some(SignInScreen::new(phase)),
        }
    }

    /// Starts the login as a job; `device` asks for a code, as `--device`.
    fn start_sign_in(&mut self, device: bool) {
        let Some(target) = self.sign_in_target().cloned() else {
            return;
        };
        self.sign_in.abort();
        let generation = self.sign_in.generation;
        let events = self.sign_in.events.clone();
        let opener = Arc::clone(&self.sign_in.opener);
        let options = LoginOptions {
            device,
            environment: self.sign_in.environment,
            ..LoginOptions::default()
        };
        self.show_phase(Phase::Starting);
        let job = tokio::spawn(async move {
            let notices = events.clone();
            let notify = move |notice: SignInNotice| {
                let _ = notices.send(Outcome::new(move |app: &mut TaskApp| {
                    app.on_sign_in_notice(generation, notice)
                }));
            };
            let mut prompt = WindowPrompt {
                events: events.clone(),
                generation,
            };
            let result = remote::login_with_prompt(
                &target.server,
                options,
                &target.login_dir,
                &*opener,
                &notify,
                &mut prompt,
            )
            .await;
            let _ = events.send(Outcome::new(move |app: &mut TaskApp| {
                app.on_sign_in_done(generation, result)
            }));
        });
        self.sign_in.job = Some(job.abort_handle());
    }

    fn on_sign_in_notice(&mut self, generation: u64, notice: SignInNotice) {
        if generation != self.sign_in.generation {
            return;
        }
        let phase = match notice {
            SignInNotice::Browser {
                url,
                device_offered,
                ..
            } => Phase::Browser {
                url,
                device_offered,
                gateway: false,
            },
            SignInNotice::Gateway { url } => Phase::Browser {
                url,
                device_offered: true,
                gateway: true,
            },
            SignInNotice::Device {
                uri,
                complete,
                code,
            } => Phase::Device {
                uri,
                complete,
                code,
            },
        };
        self.show_phase(phase);
    }

    fn on_code_request(
        &mut self,
        generation: u64,
        url: String,
        again: bool,
        reply: oneshot::Sender<Option<String>>,
    ) {
        if generation != self.sign_in.generation {
            return;
        }
        self.show_phase(Phase::GatewayCode { url, again });
        if let Some(screen) = self.screen_mut() {
            screen.answer = Some(reply);
        }
    }

    fn on_sign_in_done(&mut self, generation: u64, result: Result<LoginSummary, SignInError>) {
        if generation != self.sign_in.generation {
            return;
        }
        self.sign_in.job = None;
        match result {
            Ok(summary) => self.after_login(&summary),
            Err(SignInError::NotPublished { server }) => self.show_phase(Phase::Failed {
                message: format!(
                    "{server} publishes no login configuration. Run `narsor-cli auth login \
                     --issuer <issuer> --client-id <client>` in a terminal (with --scope or \
                     --extra-param as your identity provider needs), then check again."
                ),
                not_published: true,
            }),
            Err(SignInError::Failed(error)) => self.show_phase(Phase::Failed {
                message: error.message,
                not_published: false,
            }),
        }
    }

    /// The server said who signed in: the reads start, or the claim step
    /// follows.
    fn after_login(&mut self, summary: &LoginSummary) {
        match remote::next_step(summary, CodeSource::Terminal) {
            NextStep::Owner => self.signed_in(),
            step @ (NextStep::OwnedByAnother | NextStep::AssignedToAnother { .. }) => {
                let lines = remote::step_text(&step)
                    .map(|text| {
                        text.lines()
                            .filter(|line| !line.starts_with("Owner: "))
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                self.connection.on_signed_out(SignInCause::NotOwner);
                self.show_phase(Phase::NotOwner {
                    lines,
                    can_claim: false,
                });
            }
            _ => {
                self.connection.on_signed_out(SignInCause::Unclaimed);
                self.show_phase(Phase::Claim {
                    note: None,
                    sending: false,
                });
            }
        }
    }

    /// Signed in as the owner: the window closes, and the reads start again
    /// with the new login.
    fn signed_in(&mut self) {
        self.sign_in.abort();
        self.sign_in.screen = None;
        self.sign_in.dismissed = false;
        self.connection.on_signed_in();
        self.start_refresh();
        self.start_usage_if_due(Instant::now());
        self.start_catalogue();
    }

    /// Asks the server who the token is, before the first read of a remote
    /// server: a person who does not own the instance sees the claim step
    /// or the reason. Nothing for the local daemon.
    pub fn start_owner_check(&mut self) {
        if matches!(self.credential, CredentialSource::Daemon) {
            return;
        }
        let client = self.client.clone();
        let events = self.sign_in.events.clone();
        tokio::spawn(async move {
            let who = client.whoami().await;
            let _ = events.send(Outcome::new(move |app: &mut TaskApp| {
                app.on_owner_check(who.map(LoginSummary::from))
            }));
        });
    }

    fn on_owner_check(&mut self, who: Result<LoginSummary, ClientError>) {
        match who {
            Ok(summary) if summary.owner => {
                // A check after "no published configuration": someone
                // signed in from a terminal meanwhile.
                if self.sign_in.screen.is_some() {
                    self.signed_in();
                }
            }
            Ok(summary) => self.after_login(&summary),
            Err(error) => {
                if !self.sign_out_for(&error) {
                    if let Some(Phase::Failed { .. }) = self.sign_in_screen().map(|s| s.phase()) {
                        self.show_phase(Phase::Failed {
                            message: failure_reason(&error),
                            not_published: true,
                        });
                    }
                }
            }
        }
    }

    fn send_claim_code(&mut self) {
        let Some(screen) = self.screen_mut() else {
            return;
        };
        let code = screen.field.value().trim().to_string();
        if code.is_empty() {
            return;
        }
        screen.phase = Phase::Claim {
            note: None,
            sending: true,
        };
        let client = self.client.clone();
        let events = self.sign_in.events.clone();
        tokio::spawn(async move {
            let answer = remote::send_claim_code(&client, &code).await;
            let _ = events.send(Outcome::new(move |app: &mut TaskApp| {
                app.on_claim_answer(answer)
            }));
        });
    }

    fn on_claim_answer(&mut self, answer: Result<ClaimAnswer, ClientError>) {
        if !matches!(
            self.sign_in_screen().map(SignInScreen::phase),
            Some(Phase::Claim { .. })
        ) {
            return;
        }
        let note = match answer {
            Ok(ClaimAnswer::Accepted | ClaimAnswer::TrustedMode) => {
                self.signed_in();
                return;
            }
            Ok(ClaimAnswer::Refused) => WRONG_CLAIM_CODE.to_string(),
            Err(error) => format!("The claim failed: {}", failure_reason(&error)),
        };
        self.show_phase(Phase::Claim {
            note: Some(note),
            sending: false,
        });
    }

    /// A key while the window is shown: it takes every key.
    pub(super) fn on_sign_in_key(&mut self, key: KeyEvent) -> Request {
        let can_sign_in = self.sign_in_target().is_some();
        let Some(screen) = self.sign_in.screen.as_mut() else {
            return Request::None;
        };
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if screen.takes_text() {
            match key.code {
                KeyCode::Esc => match screen.phase {
                    Phase::Claim { .. } => screen.set_phase(Phase::NotOwner {
                        lines: vec![NOT_CLAIMED.to_string()],
                        can_claim: true,
                    }),
                    _ => self.dismiss_sign_in(),
                },
                KeyCode::Enter => match screen.phase {
                    Phase::Claim { .. } => self.send_claim_code(),
                    _ => {
                        let code = screen.field.value().trim().to_string();
                        if let (false, Some(reply)) = (code.is_empty(), screen.answer.take()) {
                            let _ = reply.send(Some(code));
                            screen.set_phase(Phase::Starting);
                        }
                    }
                },
                KeyCode::Char(character) if plain => screen.field.insert(character),
                KeyCode::Backspace => screen.field.backspace(),
                KeyCode::Delete => screen.field.delete(),
                KeyCode::Left => screen.field.left(),
                KeyCode::Right => screen.field.right(),
                KeyCode::Home => screen.field.home(),
                KeyCode::End => screen.field.end(),
                _ => {}
            }
            return Request::None;
        }
        match (key.code, screen.phase.clone()) {
            (KeyCode::Esc, _) => self.dismiss_sign_in(),
            (KeyCode::Char('q'), _) if plain => {
                self.open_view_menu(super::view_menu::MenuItem::Quit)
            }
            (KeyCode::Enter, Phase::Offer) => self.start_sign_in(false),
            (
                KeyCode::Enter,
                Phase::Failed {
                    not_published: true,
                    ..
                },
            ) => self.start_owner_check(),
            (KeyCode::Enter, Phase::Failed { .. }) => self.start_sign_in(false),
            (KeyCode::Enter, Phase::NotOwner { .. }) if can_sign_in => self.start_sign_in(false),
            (
                KeyCode::Char('c'),
                Phase::NotOwner {
                    can_claim: true, ..
                },
            ) if plain => screen.set_phase(Phase::Claim {
                note: None,
                sending: false,
            }),
            (
                KeyCode::Char('d'),
                Phase::Browser {
                    device_offered: true,
                    ..
                },
            ) if plain => self.start_sign_in(true),
            _ => {}
        }
        Request::None
    }

    /// A paste while the window is shown: text for its field, if it has one.
    pub(super) fn on_sign_in_paste(&mut self, pasted: &str) {
        if let Some(screen) = self.sign_in.screen.as_mut() {
            if screen.takes_text() {
                let line: String = pasted.chars().filter(|ch| !ch.is_control()).collect();
                screen.field.insert_str(&line);
            }
        }
    }
}

/// Draws the sign-in window in the middle of `area`, when it is shown; it
/// fits any area down to the smallest terminal.
pub fn render(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    app: &TaskApp,
    styles: &Styles,
) {
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    use ratatui::widgets::{Clear, Paragraph, Wrap};

    let Some(screen) = app.sign_in_screen() else {
        return;
    };
    if area.width == 0 || area.height == 0 {
        return;
    }
    let server = app
        .sign_in_target()
        .map_or("the server", |target| target.server.as_str());
    let lines: Vec<Line> = screen
        .lines(server, app.connection().signed_out())
        .into_iter()
        .map(Line::raw)
        .collect();
    let width = area.width.min(76);
    // Two for the frame, two for the padding, and some room for lines that
    // wrap.
    let wanted = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_mul(2)
        + 4;
    let height = area.height.min(wanted.max(7));
    let place = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = styles.padded(styles.popup(SIGN_IN_TITLE, Role::Focus));
    let inner = block.inner(place);
    frame.render_widget(Clear, place);
    frame.render_widget(block, place);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// The title of the window.
pub const SIGN_IN_TITLE: &str = "Sign in";

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use super::*;
    use crate::controller_protocol::TaskListResponse;
    use crate::tui::connection::LinkState;
    use crate::tui::task_app::TaskApp;

    /// A live application whose token comes from `source`.
    fn live_app(source: CredentialSource) -> TaskApp {
        let client = ApiClient::new(SocketAddr::from(([127, 0, 0, 1], 9)), "token");
        let mut app = TaskApp::new(client, "alice", None).with_credential(source);
        app.connection.on_data(Instant::now());
        app
    }

    fn header(app: &TaskApp) -> String {
        app.connection().status(Instant::now()).text
    }

    #[test]
    fn a_lost_login_on_the_event_stream_is_not_no_connection() {
        let mut app = live_app(login());

        app.on_stream(Some(Err(ClientError::LoginNeeded {
            missing: false,
            detail: "expired".into(),
        })));

        assert_eq!(header(&app), "not signed in: login expired or revoked");
        assert!(app.stream_ended());
        assert!(app.notifier().latest().is_none());
    }

    #[test]
    fn a_transport_failure_while_signed_in_still_retries() {
        let mut app = live_app(login());

        app.on_read_failure(&ClientError::Unavailable("down".into()), Instant::now());

        assert!(matches!(
            app.connection().state(),
            LinkState::Retrying { .. }
        ));
    }

    #[test]
    fn a_good_read_after_a_rejected_token_file_is_live_again() {
        let mut app = live_app(CredentialSource::Fixed(FixedSource::File));
        app.on_read_failure(&ClientError::Unauthorized, Instant::now());
        assert_eq!(
            header(&app),
            "not signed in: token rejected (--token-file/NARSOR_TOKEN_FILE)"
        );

        app.on_refresh_read(
            Ok(TaskListResponse {
                tasks: Vec::new(),
                cursor: "c1".into(),
            }),
            Err(ClientError::NotFound),
            None,
        );

        assert!(app.connection().is_live());
        assert!(!app.stream_ended());
    }

    fn login() -> CredentialSource {
        CredentialSource::Login(SignInTarget {
            server: "https://narsor.example".into(),
            login_dir: "/nonexistent".into(),
        })
    }

    #[test]
    fn classifier_maps_errors_by_credential_source() {
        let needed = |missing| ClientError::LoginNeeded {
            missing,
            detail: "d".into(),
        };
        let file = CredentialSource::Fixed(FixedSource::File);
        let rows: Vec<(
            ClientError,
            CredentialSource,
            Option<SignInCause>,
            Option<SignInCause>,
        )> = vec![
            (needed(true), login(), None, Some(SignInCause::LoginMissing)),
            (
                needed(false),
                login(),
                None,
                Some(SignInCause::LoginExpired),
            ),
            (
                ClientError::Unauthorized,
                login(),
                None,
                Some(SignInCause::TokenRejected(TokenOrigin::StoredLogin)),
            ),
            (
                ClientError::Unauthorized,
                file.clone(),
                None,
                Some(SignInCause::TokenRejected(TokenOrigin::Fixed(
                    FixedSource::File,
                ))),
            ),
            (
                ClientError::Unauthorized,
                CredentialSource::Daemon,
                None,
                None,
            ),
            (ClientError::Credential("x".into()), login(), None, None),
            (ClientError::Credential("x".into()), file, None, None),
            (
                ClientError::Forbidden,
                login(),
                Some(SignInCause::NotOwner),
                Some(SignInCause::NotOwner),
            ),
            (
                ClientError::Forbidden,
                login(),
                Some(SignInCause::Unclaimed),
                Some(SignInCause::Unclaimed),
            ),
            (ClientError::Forbidden, login(), None, None),
            (ClientError::Unavailable("down".into()), login(), None, None),
        ];
        for (error, source, current, expected) in rows {
            assert_eq!(
                classify(&error, &source, current),
                expected,
                "{error:?} {source:?} {current:?}"
            );
        }
    }

    // -----------------------------------------------------------------
    // The sign-in window.
    // -----------------------------------------------------------------

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn type_text(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            press(app, KeyCode::Char(character));
        }
    }

    fn phase(app: &TaskApp) -> Option<Phase> {
        app.sign_in_screen().map(|screen| screen.phase().clone())
    }

    fn window_text(app: &TaskApp) -> String {
        app.sign_in_screen()
            .unwrap()
            .lines("https://narsor.example", app.connection().signed_out())
            .join("\n")
    }

    fn summary(owner: bool, claimed: bool, rule: Option<&str>) -> LoginSummary {
        LoginSummary {
            mode: "network".into(),
            issuer: Some("https://id.example".into()),
            subject: Some("carol".into()),
            owner,
            claimed,
            owner_rule: rule.map(|value| narsor_protocol::api::OwnerRuleView {
                claim: "email".into(),
                r#match: narsor_protocol::api::OwnerMatch::FirstBinding,
                your_value: Some(value.into()),
                bound: false,
            }),
        }
    }

    #[test]
    fn a_missing_login_opens_the_screen_at_start() {
        let mut app = live_app(login());
        app.connection = crate::tui::connection::Connection::new("alice");

        app.on_owner_check(Err(ClientError::LoginNeeded {
            missing: true,
            detail: "no login".into(),
        }));

        assert_eq!(phase(&app), Some(Phase::Offer));
        assert_eq!(header(&app), "not signed in: login missing");
        assert!(window_text(&app).contains("Not signed in: login missing."));
    }

    #[test]
    fn the_screen_opens_over_the_view_and_keeps_the_draft() {
        let mut app = live_app(login());
        app.detail_mut().set_draft("task-1", "half an answer");

        app.on_read_failure(
            &ClientError::LoginNeeded {
                missing: false,
                detail: "expired".into(),
            },
            Instant::now(),
        );
        assert_eq!(phase(&app), Some(Phase::Offer));
        press(&mut app, KeyCode::Esc);

        assert_eq!(phase(&app), None);
        assert_eq!(app.detail().draft("task-1"), Some("half an answer"));
        assert_eq!(header(&app), "not signed in: login expired or revoked");
    }

    #[test]
    fn each_notice_shows_its_address() {
        let generation = |app: &TaskApp| app.sign_in.generation;
        for (device_offered, gateway, hint) in [
            (false, false, None),
            (true, false, Some("use a device code")),
            (true, true, Some("enter a code instead")),
        ] {
            let mut app = live_app(login());
            let notice = if gateway {
                SignInNotice::Gateway {
                    url: "https://login.example/start".into(),
                }
            } else {
                SignInNotice::Browser {
                    url: "https://login.example/start".into(),
                    device_offered,
                    remote: false,
                }
            };

            app.on_sign_in_notice(generation(&app), notice);

            assert!(window_text(&app).contains("https://login.example/start"));
            let hints = app.sign_in_hints().unwrap();
            let d = hints
                .iter()
                .find(|(key, _)| key == "d")
                .map(|(_, label)| *label);
            assert_eq!(d, hint, "device {device_offered} gateway {gateway}");
        }

        let mut app = live_app(login());
        app.on_sign_in_notice(
            generation(&app),
            SignInNotice::Device {
                uri: "https://id.example/activate".into(),
                complete: None,
                code: "WDJB-MJHT".into(),
            },
        );
        let text = window_text(&app);
        assert!(text.contains("https://id.example/activate") && text.contains("WDJB-MJHT"));

        let (reply, _answer) = oneshot::channel();
        app.on_code_request(
            generation(&app),
            "https://login.example/start".into(),
            false,
            reply,
        );
        assert!(window_text(&app).contains("https://login.example/start"));
        assert_eq!(app.sign_in_screen().unwrap().field(), "");
    }

    #[test]
    fn a_typed_gateway_code_goes_to_the_login() {
        let mut app = live_app(login());
        let (reply, mut answer) = oneshot::channel();
        let generation = app.sign_in.generation;
        app.on_code_request(generation, "https://login.example".into(), false, reply);

        type_text(&mut app, "abcd-efgh");
        press(&mut app, KeyCode::Enter);

        assert_eq!(answer.try_recv().unwrap(), Some("abcd-efgh".to_string()));
        let (reply, _answer) = oneshot::channel();
        app.on_code_request(generation, "https://login.example".into(), true, reply);
        assert!(window_text(&app).contains(WRONG_GATEWAY_CODE));
    }

    #[tokio::test]
    async fn esc_cancels_and_the_screen_stays_closed_until_l() {
        for before_esc in [None, Some(KeyCode::Enter)] {
            let mut app = live_app(login());
            let lost = ClientError::LoginNeeded {
                missing: false,
                detail: "expired".into(),
            };
            app.on_read_failure(&lost, Instant::now());
            if let Some(key) = before_esc {
                press(&mut app, key);
                assert_eq!(phase(&app), Some(Phase::Starting));
            }

            press(&mut app, KeyCode::Esc);

            assert_eq!(phase(&app), None);
            assert!(app.sign_in.job.is_none());
            assert_eq!(header(&app), "not signed in: login expired or revoked");
            assert!(app.sign_in_offered());
            app.on_read_failure(&lost, Instant::now());
            assert_eq!(phase(&app), None, "a later failed read does not reopen it");
            press(&mut app, KeyCode::Char('L'));
            assert_eq!(phase(&app), Some(Phase::Offer));
        }
    }

    #[tokio::test]
    async fn l_opens_the_window_outside_the_tasks_view() {
        let mut app = live_app(login());
        app.open_history(TaskListResponse {
            tasks: Vec::new(),
            cursor: "c1".into(),
        });
        app.on_read_failure(
            &ClientError::LoginNeeded {
                missing: false,
                detail: "expired".into(),
            },
            Instant::now(),
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.sign_in_offered());

        press(&mut app, KeyCode::Char('L'));

        assert_eq!(phase(&app), Some(Phase::Offer));
    }

    #[tokio::test]
    async fn a_failed_login_shows_the_cause_and_retries() {
        for (error, expected) in [
            (
                SignInError::Failed(crate::cli::commands::CliError::failure(
                    "The login was not finished in time.",
                )),
                "The login was not finished in time.",
            ),
            (
                SignInError::NotPublished {
                    server: "https://narsor.example".into(),
                },
                "narsor-cli auth login --issuer",
            ),
        ] {
            let mut app = live_app(login());
            let generation = app.sign_in.generation;

            app.on_sign_in_done(generation, Err(error));

            assert!(
                window_text(&app).contains(expected),
                "{}",
                window_text(&app)
            );
            press(&mut app, KeyCode::Enter);
            let retried = phase(&app);
            assert!(
                matches!(
                    retried,
                    Some(
                        Phase::Starting
                            | Phase::Failed {
                                not_published: true,
                                ..
                            }
                    )
                ),
                "{retried:?}"
            );
        }
    }

    #[test]
    fn a_fixed_token_source_offers_no_sign_in() {
        let mut app = live_app(CredentialSource::Fixed(FixedSource::Env));

        app.on_read_failure(&ClientError::Unauthorized, Instant::now());
        press(&mut app, KeyCode::Char('L'));

        assert_eq!(header(&app), "not signed in: token rejected (NARSOR_TOKEN)");
        assert_eq!(phase(&app), None);
        assert!(!app.sign_in_offered());
        let said = &app.notifier().latest().unwrap().text;
        assert!(said.contains("NARSOR_TOKEN"), "{said}");
    }

    #[test]
    fn the_owner_check_picks_the_phase() {
        let mut owner = live_app(login());
        owner.on_owner_check(Ok(summary(true, true, None)));
        assert_eq!(phase(&owner), None);
        assert!(owner.connection().is_live());

        let mut unclaimed = live_app(login());
        unclaimed.on_owner_check(Ok(summary(false, false, None)));
        assert!(matches!(phase(&unclaimed), Some(Phase::Claim { .. })));
        assert_eq!(header(&unclaimed), "no owner yet: claim code needed");

        let mut taken = live_app(login());
        taken.on_owner_check(Ok(summary(false, true, None)));
        let text = window_text(&taken);
        assert!(text.contains(NOT_OWNER) && text.contains("owned by another identity"));
        assert_eq!(header(&taken), "not the owner of this instance");

        let mut assigned = live_app(login());
        assigned.on_owner_check(Ok(summary(false, false, Some("carol@example.com"))));
        let text = window_text(&assigned);
        assert!(
            text.contains("Owner claim: email = carol@example.com"),
            "{text}"
        );
    }

    #[test]
    fn a_refused_claim_code_asks_again_and_esc_gives_not_claimed() {
        let mut app = live_app(login());
        app.on_owner_check(Ok(summary(false, false, None)));
        type_text(&mut app, "old-code");

        app.on_claim_answer(Ok(ClaimAnswer::Refused));

        assert!(window_text(&app).contains(WRONG_CLAIM_CODE));
        assert_eq!(app.sign_in_screen().unwrap().field(), "");
        press(&mut app, KeyCode::Esc);
        assert!(window_text(&app).contains(NOT_CLAIMED));
        let hints = app.sign_in_hints().unwrap();
        let labels: Vec<&str> = hints.iter().map(|(_, label)| *label).collect();
        assert_eq!(
            labels,
            ["enter the claim code", "sign in again", "close", "quit"]
        );
    }

    #[tokio::test]
    async fn sign_in_again_from_not_owner_starts_a_new_login() {
        let mut app = live_app(login());
        app.on_owner_check(Ok(summary(false, true, None)));

        press(&mut app, KeyCode::Char('q'));
        assert!(app.view_menu().is_open());
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);

        assert_eq!(phase(&app), Some(Phase::Starting));
    }

    /// The rows of one frame of `app` drawn at `width`×`height`.
    fn drawn(app: &mut TaskApp, width: u16, height: u16) -> Vec<String> {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                super::super::layout::render(frame, app, &Styles::new(true), Instant::now())
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn the_sign_in_window_is_drawn_on_any_terminal_with_only_its_keys() {
        let mut app = live_app(login());
        app.on_read_failure(
            &ClientError::LoginNeeded {
                missing: true,
                detail: "no login".into(),
            },
            Instant::now(),
        );

        let small = drawn(&mut app, 20, 6).join("\n");
        let large = drawn(&mut app, 100, 30);

        assert!(small.contains(SIGN_IN_TITLE), "{small}");
        let bar = large.last().unwrap();
        assert!(bar.contains("sign in") && bar.contains("close"), "{bar}");
        assert!(!bar.contains("help"), "{bar}");
        let header = &large[0];
        assert!(header.contains("not signed in: login missing"), "{header}");
    }
}
