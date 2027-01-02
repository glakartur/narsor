//! `narsor-cli auth login`, refresh and `auth logout` through the real
//! gateway, with a fake provider that knows only a confidential client.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser as _;
use futures::future::BoxFuture;
use narsor::api::login::{fresh_access_token, load_login, login_path, save_login, CodePrompt};
use narsor::cli::remote::{login, login_with_prompt, logout, LoginOptions};
use narsor_auth::testing::{FakeIssuer, CLIENT_ID, CLIENT_SECRET};
use narsor_gateway::decision::Timing;
use narsor_gateway::fleet::Fleet;
use narsor_gateway::instance_api::HttpInstanceApi;
use narsor_gateway::kube::MemoryKube;
use narsor_gateway::proxy::{router, GatewayState};
use narsor_gateway::settings::{Args, GatewaySettings};
use narsor_gateway::supervisor::Supervisor;

/// One gateway with Alice's instance behind it; `tui_sign_in` uses it too.
pub(crate) struct Platform {
    /// Alice's instance through the gateway.
    pub(crate) server: String,
    issuer: FakeIssuer,
    /// The client secret and the login store.
    pub(crate) dir: std::path::PathBuf,
}

impl Drop for Platform {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn listen() -> (tokio::net::TcpListener, u16) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

impl Platform {
    /// `localhost` is the login host and `127.0.0.1` the instances' host of
    /// one gateway in path mode.
    pub(crate) async fn start() -> Platform {
        let issuer = FakeIssuer::start().await;
        let dir = std::env::temp_dir().join(format!("narsor-gateway-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let secret_file = dir.join("client-secret");
        std::fs::write(&secret_file, CLIENT_SECRET).unwrap();

        let (instance, instance_port) = listen().await;
        let signed_in = |headers: &HeaderMap| headers.contains_key(header::AUTHORIZATION);
        let routes = Router::new()
            .route(
                "/auth/v1/whoami",
                get(move |headers: HeaderMap| async move {
                    if !signed_in(&headers) {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    Ok(Json(serde_json::json!({
                        "mode": "network", "issuer": "i", "subject": "alice",
                        "owner": true, "claimed": true, "expires_at": null
                    })))
                }),
            )
            .route(
                "/control/v1/tasks",
                get(move |headers: HeaderMap| async move {
                    if !signed_in(&headers) {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    Ok(Json(serde_json::json!({"tasks": [], "cursor": "c1"})))
                }),
            );
        tokio::spawn(async move { axum::serve(instance, routes).await.unwrap() });

        let (listener, port) = listen().await;
        let settings = GatewaySettings::from_args(
            Args::try_parse_from([
                "narsor-gateway",
                "--route-mode=path",
                "--oidc-audience=narsor",
                "--trusted-proxies=127.0.0.0/8",
                "--upstream-template=http://127.0.0.1:{port}",
                &format!("--oidc-issuer={}", issuer.issuer()),
                &format!("--oidc-client-id={CLIENT_ID}"),
                &format!("--login-url=http://localhost:{port}"),
                &format!("--login-client-secret-file={}", secret_file.display()),
                &format!("--public-port={instance_port}"),
            ])
            .unwrap(),
        )
        .unwrap();
        let kube = Arc::new(MemoryKube::default());
        kube.set_registry("alice", "narsor-u-alice");
        kube.set_deployment("narsor-u-alice", "narsor-server", 1);
        kube.set_deployment("narsor-u-alice", "narsor-controller", 1);
        let api = HttpInstanceApi::new(&settings.upstream_template, 1).unwrap();
        let supervisor = Supervisor::new(
            Fleet::default(),
            kube,
            Arc::new(api),
            Timing::default(),
            true,
        );
        supervisor.tick(chrono::Utc::now()).await;
        // The header is the work of the TLS proxy in front of the gateway.
        let gateway = router(Arc::new(GatewayState::new(settings, supervisor).unwrap())).layer(
            axum::middleware::map_request(|mut request: axum::extract::Request| async move {
                request
                    .headers_mut()
                    .insert("x-forwarded-proto", HeaderValue::from_static("https"));
                request
            }),
        );
        tokio::spawn(async move {
            axum::serve(
                listener,
                gateway.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        Platform {
            server: format!("http://127.0.0.1:{port}/u/alice"),
            issuer,
            dir,
        }
    }

    fn stored(&self) -> std::path::PathBuf {
        login_path(&self.dir, &self.server).unwrap()
    }

    /// Signs in with a browser on this computer.
    async fn sign_in(&self) {
        let open = |url: &str| {
            let url = url.to_string();
            tokio::spawn(async move { browse(&url).await });
        };
        let summary = login(&self.server, LoginOptions::default(), &self.dir, &open)
            .await
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(summary.subject.as_deref(), Some("alice"));
    }

    /// The stored access token has expired.
    fn expire(&self) -> String {
        let mut stored = load_login(&self.stored()).unwrap().unwrap();
        stored.tokens.expires_at = chrono::Utc::now();
        save_login(&self.stored(), &stored).unwrap();
        stored.tokens.access_token
    }
}

/// The browser: follows every redirect with the gateway's cookie, down to
/// the last page, and returns its text.
pub(crate) async fn browse(url: &str) -> String {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (mut url, mut cookie) = (url.to_string(), String::new());
    loop {
        let response = http
            .get(&url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        if let Some(set) = response.headers().get(header::SET_COOKIE) {
            cookie = set.to_str().unwrap().split(';').next().unwrap().to_string();
        }
        match response.headers().get(header::LOCATION) {
            Some(location) => url = location.to_str().unwrap().to_string(),
            None => return response.text().await.unwrap(),
        }
    }
}

/// A person who mistypes the code first.
struct Person;

impl CodePrompt for Person {
    fn ask(&mut self, login_url: &str, again: bool) -> BoxFuture<'_, Option<String>> {
        let url = login_url.to_string();
        Box::pin(async move {
            if !again {
                return Some("AAAA-AAAA".to_string());
            }
            let page = browse(&url).await;
            let code = page.split("class=\"code\">").nth(1).unwrap();
            Some(code[..9].to_lowercase())
        })
    }
}

#[tokio::test]
async fn a_login_through_the_gateway_needs_only_the_instance_url() {
    let platform = Platform::start().await;

    platform.sign_in().await;

    // The refresh goes through the gateway too, without the person.
    let expired = platform.expire();
    let token = fresh_access_token(&platform.stored(), None).await.unwrap();
    assert_ne!(token, expired);
    assert!(logout(&platform.server, &platform.dir).await.is_ok());
    assert!(!platform.stored().exists());
    assert_eq!(platform.issuer.login().revoked, ["refresh-1"]);
}

#[tokio::test]
async fn a_login_without_a_local_browser_takes_the_typed_code() {
    let platform = Platform::start().await;
    let options = LoginOptions {
        device: true,
        ..LoginOptions::default()
    };

    let summary = login_with_prompt(
        &platform.server,
        options,
        &platform.dir,
        &|_| panic!("no browser is opened here"),
        &|_| {},
        &mut Person,
    )
    .await
    .unwrap_or_else(|error| panic!("{error:?}"));

    assert_eq!(summary.subject.as_deref(), Some("alice"));
    assert!(platform.stored().exists());
}

#[tokio::test]
async fn without_a_refresh_token_the_user_is_asked_to_sign_in_again() {
    let platform = Platform::start().await;
    platform.issuer.login().refresh_tokens = false;
    platform.sign_in().await;
    platform.expire();

    let error = fresh_access_token(&platform.stored(), None)
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("narsor-cli auth login"), "{error}");
}

#[tokio::test]
async fn a_logout_that_cannot_revoke_still_deletes_the_login() {
    for revocation in [None, Some(StatusCode::BAD_REQUEST)] {
        let platform = Platform::start().await;
        platform.issuer.login().revocation = revocation;
        platform.sign_in().await;

        let signed_out = logout(&platform.server, &platform.dir).await;

        assert!(signed_out.is_ok_and(|done| done), "{revocation:?}");
        assert!(!platform.stored().exists(), "{revocation:?}");
    }
}

#[tokio::test]
async fn scopes_of_the_user_are_refused_before_a_login_starts() {
    let platform = Platform::start().await;
    let options = LoginOptions {
        scopes: vec!["profile".to_string()],
        ..LoginOptions::default()
    };

    let error = login(&platform.server, options, &platform.dir, &|_| {
        panic!("no login starts")
    })
    .await
    .unwrap_err();

    assert_eq!(error.exit_code, 2);
    assert!(error.message.contains("--scope"), "{}", error.message);
}
