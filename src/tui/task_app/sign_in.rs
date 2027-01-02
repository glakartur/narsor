//! Signing in from the interface.
//!
//! A remote server refuses a request for one of the causes of
//! [`SignInCause`]: nobody signed in, the login expired or was revoked, the
//! token was rejected, or the identity is not the owner. [`classify`] turns
//! a failed call into that cause, from the error and where the token comes
//! from ([`CredentialSource`]). The header then says `not signed in: …`
//! in place of `no connection`, and the actions that change state are
//! blocked with that reason.

use std::path::{Path, PathBuf};

use crate::api::login;
use crate::api::{ApiClient, ClientError, TokenSource};
use crate::tui::connection::{FixedSource, SignInCause, TokenOrigin};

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
}
