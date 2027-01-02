//! The sign-in window of the terminal interface, end to end: an application
//! over a client of the login store without a login signs in against the
//! in-process fake issuer ([`crate::oidc_issuer_support`]) or through the
//! gateway ([`crate::gateway_login`]), claims an instance without an owner,
//! and reads the tasks with the same client.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use narsor::api::login::FlowEnvironment;
use narsor::tui::task_app::sign_in::{remote_client, Phase};
use narsor::tui::task_app::TaskApp;

use crate::gateway_login::{browse, Platform};
use crate::oidc_issuer_support::{follow, FakeIssuer, FakeIssuerOptions};

/// A private temporary directory that deletes itself.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("narsor-sign-in-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The owner state of the stand-in instance and the claim codes it got.
#[derive(Default)]
struct Ownership {
    owner: bool,
    claims: Vec<String>,
}

type Shared = Arc<Mutex<Ownership>>;

/// A stand-in instance: it publishes `issuer` as its login, accepts the
/// tokens `issuer` issued, claims itself for `right-code`, and lists no
/// tasks to its owner.
async fn instance(issuer: &FakeIssuer, owner: bool) -> (String, Shared) {
    let config = serde_json::json!({
        "issuer": issuer.issuer(), "client_id": "narsor-cli", "scopes": [],
        "extra_params": {}, "redirect_uri": null,
    });
    let shared = Shared::new(Mutex::new(Ownership {
        owner,
        claims: Vec::new(),
    }));
    let known = {
        let issuer = issuer.clone();
        move |headers: &HeaderMap| {
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .is_some_and(|token| issuer.issued_access_tokens().contains(&token.to_string()))
        }
    };
    let (who, list, claim) = (shared.clone(), shared.clone(), shared.clone());
    let (known_who, known_list) = (known.clone(), known);
    let router = Router::new()
        .route(
            "/auth/v1/client-config",
            get(move || async move { Json(config) }),
        )
        .route(
            "/auth/v1/whoami",
            get(move |headers: HeaderMap| async move {
                if !known_who(&headers) {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                let owner = who.lock().unwrap().owner;
                Ok(Json(serde_json::json!({
                    "mode": "network", "issuer": "i", "subject": "carol",
                    "owner": owner, "claimed": owner, "expires_at": null,
                })))
            }),
        )
        .route(
            "/auth/v1/claim",
            post(move |Json(body): Json<serde_json::Value>| async move {
                let mut state = claim.lock().unwrap();
                let code = body["claim_code"].as_str().unwrap().to_string();
                state.claims.push(code.clone());
                if code != "right-code" || state.owner {
                    return Err(StatusCode::FORBIDDEN);
                }
                state.owner = true;
                Ok(Json(serde_json::json!({
                    "issuer": "i", "subject": "carol", "bound_by": "claim",
                    "bound_at": chrono::Utc::now(), "revision": 1,
                })))
            }),
        )
        .route(
            "/control/v1/tasks",
            get(move |headers: HeaderMap| async move {
                if !known_list(&headers) {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                if !list.lock().unwrap().owner {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok(Json(serde_json::json!({"tasks": [], "cursor": "c1"})))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, shared)
}

/// An application over `server` with no login in `dir`, whose sign-in
/// runs in `environment` with `opener` as the browser.
fn app(
    server: &str,
    dir: &std::path::Path,
    environment: FlowEnvironment,
    opener: impl Fn(&str) + Send + Sync + 'static,
) -> TaskApp {
    let (client, source) = remote_client(server, None, Some(dir)).unwrap();
    TaskApp::new(client, "instance", None)
        .with_credential(source)
        .with_sign_in_environment(environment, opener)
}

fn press(app: &mut TaskApp, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn header(app: &TaskApp) -> String {
    app.connection().status(std::time::Instant::now()).text
}

fn phase(app: &TaskApp) -> Option<Phase> {
    app.sign_in_screen().map(|screen| screen.phase().clone())
}

/// Applies what the sign-in sends until `done` holds.
async fn pump_until(app: &mut TaskApp, done: impl Fn(&TaskApp) -> bool) {
    while !done(app) {
        let outcome = tokio::time::timeout(Duration::from_secs(30), app.next_sign_in_outcome())
            .await
            .expect("the sign-in sent nothing in time")
            .expect("the sign-in channel is open");
        app.on_outcome(outcome);
    }
}

#[tokio::test]
async fn a_device_code_sign_in_connects_without_a_restart() {
    let issuer = FakeIssuer::start(FakeIssuerOptions {
        device: true,
        ..FakeIssuerOptions::default()
    })
    .await;
    let (server, _) = instance(&issuer, true).await;
    let dir = TempDir::new();
    let remote = FlowEnvironment {
        ssh_session: true,
        display: false,
    };
    let mut app = app(&server, &dir.0, remote, |_| panic!("no browser on SSH"));

    app.refresh().await;
    assert_eq!(header(&app), "not signed in: login missing");
    assert_eq!(phase(&app), Some(Phase::Offer));
    assert!(!app.mutation_allowed());

    press(&mut app, KeyCode::Enter);
    pump_until(&mut app, |app| {
        matches!(phase(app), Some(Phase::Device { .. }))
    })
    .await;
    let Some(Phase::Device { code, .. }) = phase(&app) else {
        unreachable!()
    };
    assert_eq!(code, "WDJB-MJHT");
    issuer.approve_device();
    pump_until(&mut app, |app| app.sign_in_screen().is_none()).await;
    assert_eq!(header(&app), "connecting to instance");
    app.drain_jobs().await;

    assert_eq!(header(&app), "live");
    assert!(app.mutation_allowed());
}

#[tokio::test]
async fn a_correct_claim_code_makes_the_tui_user_the_owner() {
    let issuer = FakeIssuer::start(FakeIssuerOptions::default()).await;
    let (server, ownership) = instance(&issuer, false).await;
    let dir = TempDir::new();
    let desktop = FlowEnvironment {
        ssh_session: false,
        display: true,
    };
    let browser = |url: &str| {
        let url = url.to_string();
        tokio::spawn(async move { follow(&url).await });
    };
    let mut app = app(&server, &dir.0, desktop, browser);
    app.refresh().await;

    press(&mut app, KeyCode::Enter);
    pump_until(&mut app, |app| {
        matches!(phase(app), Some(Phase::Claim { .. }))
    })
    .await;
    assert_eq!(header(&app), "no owner yet: claim code needed");
    for character in "right-code".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    press(&mut app, KeyCode::Enter);
    pump_until(&mut app, |app| app.sign_in_screen().is_none()).await;
    app.drain_jobs().await;

    assert_eq!(ownership.lock().unwrap().claims, ["right-code"]);
    assert_eq!(header(&app), "live");
}

#[tokio::test]
async fn a_typed_gateway_code_completes_the_sign_in() {
    let platform = Platform::start().await;
    let no_display = FlowEnvironment {
        ssh_session: false,
        display: false,
    };
    let mut app = app(&platform.server, &platform.dir, no_display, |_| {
        panic!("no browser without a display")
    });
    app.refresh().await;
    assert_eq!(phase(&app), Some(Phase::Offer));

    press(&mut app, KeyCode::Enter);
    pump_until(&mut app, |app| {
        matches!(phase(app), Some(Phase::GatewayCode { .. }))
    })
    .await;
    let Some(Phase::GatewayCode { url, .. }) = phase(&app) else {
        unreachable!()
    };
    let shown = app.sign_in_screen().unwrap().lines(&platform.server, None);
    assert!(shown.iter().any(|line| line.contains(&url)), "{shown:?}");
    let page = browse(&url).await;
    let code = &page.split("class=\"code\">").nth(1).unwrap()[..9];
    for character in code.chars() {
        press(&mut app, KeyCode::Char(character));
    }
    press(&mut app, KeyCode::Enter);
    pump_until(&mut app, |app| app.sign_in_screen().is_none()).await;
    app.drain_jobs().await;

    assert_eq!(header(&app), "live");
    assert!(app.mutation_allowed());
}
