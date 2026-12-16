//! `narsor-cli auth login`: the provider-neutral OIDC client (discovery,
//! PKCE on a loopback redirect, device code), the login store with its
//! refresh, and the commands — all against the in-process fake issuer of
//! [`crate::oidc_issuer_support`].

use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use narsor::api::login::{
    authorization_code_login, choose_flow, choose_token_source, device_login, discover,
    fetch_client_config, fresh_access_token, load_login, login_path, save_login, FlowEnvironment,
    LoginError, LoginFlow, ProviderMetadata, StoredLogin, TokenSet,
};
use narsor::api::{OidcClientConfig, TokenSource};
use narsor::cli::remote::{login, logout, LoginOptions};

use crate::oidc_issuer_support::{follow, FakeIssuer, FakeIssuerOptions};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

fn client(issuer: &str, extra_params: &[(&str, &str)]) -> OidcClientConfig {
    OidcClientConfig {
        issuer: issuer.to_string(),
        client_id: "narsor-cli".to_string(),
        scopes: Vec::new(),
        extra_params: extra_params
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        redirect_uri: None,
        gateway_login: None,
    }
}

/// An `open` callback that plays the browser: it follows the URL in the
/// background, after `first` (a stray request) when given.
fn browser(first: Option<&'static str>) -> impl Fn(&str) + Send + Sync {
    move |url: &str| {
        let url = url.to_string();
        tokio::spawn(async move {
            if let Some(path) = first {
                let callback = redirect_of(&url);
                let stray = format!(
                    "http://{}:{}{path}",
                    callback.host_str().unwrap(),
                    callback.port().unwrap()
                );
                let status = reqwest::get(stray).await.unwrap().status();
                assert_eq!(status, StatusCode::NOT_FOUND);
            }
            follow(&url).await;
        });
    }
}

/// The `redirect_uri` an authorization URL carries.
fn redirect_of(url: &str) -> reqwest::Url {
    let url = reqwest::Url::parse(url).unwrap();
    let (_, redirect) = url
        .query_pairs()
        .find(|(key, _)| key == "redirect_uri")
        .unwrap();
    reqwest::Url::parse(&redirect).unwrap()
}

fn param(url: &str, name: &str) -> String {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap()
}

#[tokio::test]
async fn authorization_code_login_sends_pkce_and_extra_params() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let metadata = discover(&issuer.issuer()).await.unwrap();
    let client = client(&issuer.issuer(), &[("audience", "https://narsor.example")]);

    let tokens = authorization_code_login(&metadata, &client, &browser(None), LOGIN_TIMEOUT)
        .await
        .unwrap();

    assert_eq!(
        issuer.issued_access_tokens(),
        vec![tokens.access_token.clone()]
    );
    assert!(tokens.refresh_token.as_deref().unwrap().starts_with("rt-"));
    let authorize = &issuer.authorize_params()[0];
    assert_eq!(authorize["code_challenge_method"], "S256");
    assert_eq!(authorize["audience"], "https://narsor.example");
    assert_eq!(authorize["scope"], "openid offline_access");
    assert_eq!(authorize["response_type"], "code");
    assert_eq!(authorize["state"].len(), 43);
    // The fake answers invalid_grant to a verifier that does not match.
    assert_eq!(issuer.token_calls("authorization_code"), 1);
    assert!(!format!("{tokens:?}").contains(&tokens.access_token));
}

#[tokio::test]
async fn stray_requests_do_not_end_the_login() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let metadata = discover(&issuer.issuer()).await.unwrap();

    let tokens = authorization_code_login(
        &metadata,
        &client(&issuer.issuer(), &[]),
        &browser(Some("/favicon.ico")),
        LOGIN_TIMEOUT,
    )
    .await
    .unwrap();

    assert!(tokens.access_token.starts_with("at-"));
}

#[tokio::test]
async fn a_denied_callback_ends_the_login() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let metadata = discover(&issuer.issuer()).await.unwrap();
    let open = |url: &str| {
        let callback = redirect_of(url);
        let state = param(url, "state");
        tokio::spawn(async move {
            let query = format!("error=access_denied&error_description=no%0Away&state={state}");
            reqwest::get(format!("{callback}?{query}")).await.unwrap();
        });
    };

    let error = authorization_code_login(
        &metadata,
        &client(&issuer.issuer(), &[]),
        &open,
        LOGIN_TIMEOUT,
    )
    .await
    .unwrap_err();

    assert!(
        matches!(&error, LoginError::Denied(text) if text.contains("access_denied") && !text.contains('\n')),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_callback_with_another_state_does_not_end_the_login() {
    // A stale tab or another local process must not cancel the login.
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let metadata = discover(&issuer.issuer()).await.unwrap();
    let open = |url: &str| {
        let callback = redirect_of(url);
        let url = url.to_string();
        tokio::spawn(async move {
            for query in [
                "code=stolen&state=forged",
                "error=access_denied&state=stale",
            ] {
                let status = reqwest::get(format!("{callback}?{query}"))
                    .await
                    .unwrap()
                    .status();
                assert_eq!(status, StatusCode::BAD_REQUEST);
            }
            follow(&url).await;
        });
    };

    let tokens = authorization_code_login(
        &metadata,
        &client(&issuer.issuer(), &[]),
        &open,
        LOGIN_TIMEOUT,
    )
    .await
    .unwrap();

    assert!(tokens.access_token.starts_with("at-"));
}

#[tokio::test]
async fn a_localhost_redirect_refuses_a_port_taken_on_ipv6() {
    // Another local user listening on [::1]:<port> would get the callback.
    let Ok(taken) = tokio::net::TcpListener::bind("[::1]:0").await else {
        return; // no IPv6 loopback here
    };
    let port = taken.local_addr().unwrap().port();
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let metadata = discover(&issuer.issuer()).await.unwrap();
    let client = OidcClientConfig {
        redirect_uri: Some(format!("http://localhost:{port}/callback")),
        ..client(&issuer.issuer(), &[])
    };
    let opened = std::sync::atomic::AtomicBool::new(false);
    let open = |_: &str| opened.store(true, std::sync::atomic::Ordering::SeqCst);

    let error = authorization_code_login(&metadata, &client, &open, LOGIN_TIMEOUT)
        .await
        .unwrap_err();

    assert!(error.to_string().contains(&port.to_string()), "{error}");
    assert!(!opened.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn choose_flow_prefers_the_device_code_only_where_a_browser_cannot_help() {
    let metadata = |device: bool| ProviderMetadata {
        issuer: "https://issuer.example".to_string(),
        authorization_endpoint: "https://issuer.example/authorize".to_string(),
        token_endpoint: "https://issuer.example/token".to_string(),
        device_authorization_endpoint: device.then(|| "https://issuer.example/device".to_string()),
        revocation_endpoint: None,
    };
    for (requested, device, ssh_session, display, expected) in [
        (true, false, false, true, Err(())),
        (true, true, false, true, Ok(LoginFlow::DeviceCode)),
        (false, true, true, false, Ok(LoginFlow::DeviceCode)),
        (false, false, true, false, Ok(LoginFlow::AuthorizationCode)),
        (false, true, false, true, Ok(LoginFlow::AuthorizationCode)),
    ] {
        let env = FlowEnvironment {
            ssh_session,
            display,
        };
        let chosen = choose_flow(requested, &metadata(device), &env);
        match expected {
            Ok(flow) => assert_eq!(chosen.unwrap(), flow),
            Err(()) => assert!(matches!(chosen, Err(LoginError::DeviceUnsupported))),
        }
    }
}

#[tokio::test]
async fn device_login_polls_until_approved() {
    let issuer = FakeIssuer::start(FakeIssuerOptions {
        device: true,
        ..FakeIssuerOptions::default()
    })
    .await;
    let metadata = discover(&issuer.issuer()).await.unwrap();
    let approver = issuer.clone();
    let shown = std::sync::Mutex::new(None);
    let show = |prompt: &narsor::api::login::DevicePrompt| {
        *shown.lock().unwrap() = Some(prompt.user_code.clone());
        approver.approve_device();
    };

    let tokens = device_login(
        &metadata,
        &client(&issuer.issuer(), &[]),
        &show,
        LOGIN_TIMEOUT,
    )
    .await
    .unwrap();

    assert!(tokens.access_token.starts_with("at-"));
    assert_eq!(shown.lock().unwrap().as_deref(), Some("WDJB-MJHT"));
    assert_eq!(
        issuer.token_calls("urn:ietf:params:oauth:grant-type:device_code"),
        3
    );
}

#[tokio::test]
async fn discovery_must_name_the_configured_issuer() {
    let issuer = FakeIssuer::start(FakeIssuerOptions {
        document_issuer_suffix: "/other",
        ..FakeIssuerOptions::default()
    })
    .await;

    let error = discover(&issuer.issuer()).await.unwrap_err();

    assert!(matches!(error, LoginError::Issuer(_)), "{error:?}");
}

#[tokio::test]
async fn client_config_is_read_under_the_path_prefix() {
    let config = client("https://issuer.example", &[("audience", "narsor")]);
    for served in [true, false] {
        let mut router = Router::new();
        if served {
            let config = config.clone();
            router = router.route(
                "/u/ann/auth/v1/client-config",
                get(move || async move { Json(config) }),
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let fetched = fetch_client_config(&format!("http://127.0.0.1:{port}/u/ann/"))
            .await
            .unwrap();

        assert_eq!(fetched, served.then(|| config.clone()));
    }
}

// ---------------------------------------------------------------------------
// The login store and `TokenSource::Login`.

/// A private temporary directory that deletes itself.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("narsor-login-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SERVER: &str = "https://narsor.example.com/u/ann";

/// A login saved in `dir` for [`SERVER`], against `issuer`, whose access
/// token expires `expires_in` seconds from now.
async fn saved_login(
    dir: &std::path::Path,
    issuer: &FakeIssuer,
    expires_in: i64,
) -> (std::path::PathBuf, TokenSet) {
    let metadata = discover(&issuer.issuer()).await.unwrap();
    let mut tokens = authorization_code_login(
        &metadata,
        &client(&issuer.issuer(), &[]),
        &browser(None),
        LOGIN_TIMEOUT,
    )
    .await
    .unwrap();
    tokens.expires_at = chrono::Utc::now() + chrono::Duration::seconds(expires_in);
    let path = login_path(&dir.join("login"), SERVER).unwrap();
    save_login(
        &path,
        &StoredLogin {
            server_url: SERVER.to_string(),
            issuer: issuer.issuer(),
            client_id: "narsor-cli".to_string(),
            token_endpoint: metadata.token_endpoint.clone(),
            revocation_endpoint: metadata.revocation_endpoint.clone(),
            scopes: vec!["openid".to_string(), "offline_access".to_string()],
            tokens: tokens.clone(),
        },
    )
    .unwrap();
    (path, tokens)
}

#[tokio::test]
async fn a_saved_login_is_private_and_round_trips() {
    use std::os::unix::fs::PermissionsExt as _;
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let dir = TempDir::new();

    let (path, tokens) = saved_login(&dir.0, &issuer, 3600).await;

    let loaded = load_login(&path).unwrap().unwrap();
    assert_eq!(loaded.tokens, tokens);
    assert_eq!(loaded.server_url, SERVER);
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = load_login(&path).unwrap_err();
    assert!(
        error.to_string().contains(&path.display().to_string()),
        "{error}"
    );
}

#[test]
fn stores_of_two_path_prefixes_on_one_host_are_separate() {
    let dir = std::path::Path::new("/nonexistent/login");
    let ann = login_path(dir, "https://narsor.example.com/u/ann").unwrap();
    assert_ne!(
        ann,
        login_path(dir, "https://narsor.example.com/u/bob").unwrap()
    );
    assert_eq!(
        ann,
        login_path(dir, "https://narsor.example.com/u/ann/").unwrap()
    );
}

#[tokio::test]
async fn an_expired_token_is_refreshed_and_saved() {
    let issuer = FakeIssuer::start(FakeIssuerOptions {
        rotate_refresh_tokens: true,
        ..FakeIssuerOptions::default()
    })
    .await;
    let dir = TempDir::new();
    let (path, old) = saved_login(&dir.0, &issuer, -10).await;

    let token = fresh_access_token(&path, None).await.unwrap();

    assert_ne!(token, old.access_token);
    let stored = load_login(&path).unwrap().unwrap().tokens;
    assert_eq!(stored.access_token, token);
    assert_ne!(stored.refresh_token, old.refresh_token);
    assert!(stored.expires_at > chrono::Utc::now());
}

#[tokio::test]
async fn concurrent_readers_refresh_once() {
    let issuer = FakeIssuer::start(FakeIssuerOptions {
        rotate_refresh_tokens: true,
        ..FakeIssuerOptions::default()
    })
    .await;
    let dir = TempDir::new();
    let (path, _) = saved_login(&dir.0, &issuer, -10).await;

    let (first, second) = tokio::join!(
        fresh_access_token(&path, None),
        fresh_access_token(&path, None)
    );

    assert_eq!(first.unwrap(), second.unwrap());
    assert_eq!(issuer.token_calls("refresh_token"), 1);
}

#[tokio::test]
async fn a_revoked_login_asks_for_a_new_login() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let dir = TempDir::new();
    let (path, _) = saved_login(&dir.0, &issuer, -10).await;
    issuer.refuse_refresh();

    let error = fresh_access_token(&path, None).await.unwrap_err();

    assert!(
        error.to_string().contains("narsor-cli auth login"),
        "{error}"
    );
}

#[tokio::test]
async fn explicit_sources_win_over_the_login_store() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let with_store = TempDir::new();
    let (path, _) = saved_login(&with_store.0, &issuer, 3600).await;
    let store = with_store.0.join("login");
    let empty = TempDir::new();
    let explicit = TokenSource::File("/run/token".into());

    for (given, dir, expected) in [
        (
            Some(explicit.clone()),
            store.as_path(),
            Some(format!("{explicit:?}")),
        ),
        (
            None,
            store.as_path(),
            Some(format!("{:?}", TokenSource::Login(path.clone()))),
        ),
        (None, empty.0.as_path(), None),
    ] {
        let chosen = choose_token_source(given, Some(dir), SERVER);
        assert_eq!(chosen.map(|source| format!("{source:?}")), expected);
    }
}

#[tokio::test]
async fn a_rejected_token_is_refreshed_even_before_expiry() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let dir = TempDir::new();
    let (path, first) = saved_login(&dir.0, &issuer, 3600).await;
    let rejected = first.access_token.clone();
    let server = Router::new().route(
        "/auth/v1/whoami",
        get(move |headers: axum::http::HeaderMap| {
            let rejected = rejected.clone();
            async move {
                let bearer = headers["authorization"].to_str().unwrap().to_string();
                if bearer == format!("Bearer {rejected}") {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Ok(Json(serde_json::json!({
                    "mode": "network", "issuer": "i", "subject": "ann",
                    "owner": true, "claimed": true, "expires_at": null
                })))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });

    let client = narsor::api::ApiClient::remote(&url, TokenSource::Login(path)).unwrap();
    let whoami = client.whoami().await.unwrap();

    assert_eq!(whoami.subject.as_deref(), Some("ann"));
    assert_eq!(issuer.token_calls("refresh_token"), 1);
}

// ---------------------------------------------------------------------------
// `narsor-cli auth login` and `auth logout`.

/// A stand-in Narsor server: `client-config` pointing at `issuer` (or `404`
/// when `publish` is false) and `whoami`, which accepts the tokens `issuer`
/// issued unless `accept` is false.
async fn narsor_server(issuer: &FakeIssuer, publish: bool, accept: bool) -> String {
    let config = client(&issuer.issuer(), &[("audience", "https://narsor.example")]);
    let tokens = issuer.clone();
    let mut router = Router::new().route(
        "/auth/v1/whoami",
        get(move |headers: axum::http::HeaderMap| {
            let tokens = tokens.clone();
            async move {
                let bearer = headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .map(str::to_string);
                let known =
                    bearer.is_some_and(|token| tokens.issued_access_tokens().contains(&token));
                if !(accept && known) {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Ok(Json(serde_json::json!({
                    "mode": "network", "issuer": tokens.issuer(), "subject": "ann",
                    "owner": false, "claimed": false, "expires_at": null
                })))
            }
        }),
    );
    if publish {
        router = router.route(
            "/auth/v1/client-config",
            get(move || async move { Json(config) }),
        );
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

fn login_options() -> LoginOptions {
    LoginOptions {
        environment: FlowEnvironment {
            ssh_session: false,
            display: true,
        },
        ..LoginOptions::default()
    }
}

#[tokio::test]
async fn login_stores_the_token_and_reports_the_identity() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let server = narsor_server(&issuer, true, true).await;
    let dir = TempDir::new();

    let summary = login(&server, login_options(), &dir.0, &browser(None))
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));

    assert_eq!(summary.subject.as_deref(), Some("ann"));
    assert!(!summary.owner);
    assert!(!summary.claimed);
    let stored = load_login(&login_path(&dir.0, &server).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        Some(&stored.tokens.access_token),
        issuer.issued_access_tokens().last()
    );
    assert_eq!(
        issuer.authorize_params()[0]["audience"],
        "https://narsor.example"
    );
}

#[tokio::test]
async fn login_reports_a_token_the_server_rejects() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let server = narsor_server(&issuer, true, false).await;
    let dir = TempDir::new();

    let error = login(&server, login_options(), &dir.0, &browser(None))
        .await
        .unwrap_err();

    assert!(
        error.message.contains("server.oidc.audience"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn login_without_published_config_needs_issuer_and_client_id() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let server = narsor_server(&issuer, false, true).await;
    let dir = TempDir::new();

    let error = login(&server, login_options(), &dir.0, &browser(None))
        .await
        .unwrap_err();

    assert_eq!(error.exit_code, 2);
    assert!(error.message.contains("--issuer"), "{}", error.message);
    assert!(error.message.contains("--client-id"), "{}", error.message);
}

#[tokio::test]
async fn logout_revokes_and_removes_the_login() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let server = narsor_server(&issuer, true, true).await;
    let dir = TempDir::new();
    login(&server, login_options(), &dir.0, &browser(None))
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));
    let path = login_path(&dir.0, &server).unwrap();
    let refresh = load_login(&path).unwrap().unwrap().tokens.refresh_token;

    let signed_out = logout(&server, &dir.0)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));

    assert!(signed_out);
    assert!(!path.exists());
    assert_eq!(issuer.revocations(), vec![refresh.unwrap()]);
}
