//! The login host end to end: the real gateway router, a fake provider with
//! a confidential client, and the test as the program and the browser.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use clap::Parser as _;
use narsor_auth::testing::{FakeIssuer, CLIENT_ID, CLIENT_SECRET};
use narsor_gateway::decision::Timing;
use narsor_gateway::fleet::Fleet;
use narsor_gateway::instance_api::HttpInstanceApi;
use narsor_gateway::kube::MemoryKube;
use narsor_gateway::proxy::{router, GatewayState};
use narsor_gateway::settings::{Args, GatewaySettings};
use narsor_gateway::supervisor::Supervisor;
use narsor_shared::pkce;
use reqwest::{Response, StatusCode};
use serde_json::{json, Value};

const LOGIN_HOST: &str = "auth.narsor.example";
const VERIFIER: &str = "the-verifier-of-the-program";

struct Gateway {
    url: String,
    issuer: FakeIssuer,
    secret_file: std::path::PathBuf,
    /// The targets the instance got.
    seen: Arc<Mutex<Vec<String>>>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.secret_file);
    }
}

async fn serve(router: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    port
}

impl Gateway {
    /// A gateway with the login on, in front of one awake instance of `user`.
    async fn start(user: &str, route_mode: &[&str]) -> Gateway {
        let issuer = FakeIssuer::start().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let targets = Arc::clone(&seen);
        let port = serve(
            Router::new().fallback(move |request: axum::extract::Request| {
                targets.lock().unwrap().push(request.uri().to_string());
                async { "instance" }
            }),
        )
        .await;
        let secret_file =
            std::env::temp_dir().join(format!("narsor-login-{}", pkce::random_token()));
        std::fs::write(&secret_file, format!("{CLIENT_SECRET}\n")).unwrap();
        let (issuer_url, port) = (issuer.issuer(), port.to_string());
        let mut argv = vec![
            "narsor-gateway",
            "--oidc-issuer",
            &issuer_url,
            "--oidc-audience",
            "narsor",
            "--oidc-client-id",
            CLIENT_ID,
            "--login-url",
            "https://auth.narsor.example",
            "--login-client-secret-file",
            secret_file.to_str().unwrap(),
            "--public-port",
            &port,
            "--upstream-template",
            "http://127.0.0.1:{port}",
            "--trusted-proxies",
            "127.0.0.0/8",
        ];
        argv.extend_from_slice(route_mode);
        let settings = GatewaySettings::from_args(Args::try_parse_from(argv).unwrap()).unwrap();
        let kube = Arc::new(MemoryKube::default());
        let namespace = format!("narsor-u-{user}");
        kube.set_registry(user, &namespace);
        kube.set_deployment(&namespace, "narsor-server", 1);
        kube.set_deployment(&namespace, "narsor-controller", 1);
        let api = HttpInstanceApi::new(&settings.upstream_template, 1).unwrap();
        let supervisor = Supervisor::new(
            Fleet::default(),
            kube,
            Arc::new(api),
            Timing::default(),
            true,
        );
        supervisor.tick(chrono::Utc::now()).await;
        let state = Arc::new(GatewayState::new(settings, supervisor).unwrap());
        Gateway {
            url: format!("http://127.0.0.1:{}", serve(router(state)).await),
            issuer,
            secret_file,
            seen,
        }
    }

    async fn path_mode() -> Gateway {
        Self::start("alice", &["--route-mode", "path"]).await
    }

    fn request(
        &self,
        method: reqwest::Method,
        host: &str,
        target: &str,
    ) -> reqwest::RequestBuilder {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .request(method, format!("{}{target}", self.url))
            .header("Host", host)
            .header("X-Forwarded-Proto", "https")
    }

    async fn get(&self, host: &str, target: &str) -> Response {
        self.request(reqwest::Method::GET, host, target)
            .send()
            .await
            .unwrap()
    }

    async fn post_form(&self, target: &str, form: &[(&str, &str)]) -> (StatusCode, Value) {
        let response = self
            .request(reqwest::Method::POST, LOGIN_HOST, target)
            .form(form)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn start_login(&self, redirect: Option<&str>) -> Response {
        let mut body = json!({"code_challenge": pkce::challenge(VERIFIER)});
        if let Some(uri) = redirect {
            body["redirect"] = json!({"uri": uri, "state": "program-state"});
        }
        self.request(reqwest::Method::POST, LOGIN_HOST, "/v1/login")
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// The program starts a login and a browser opens it and signs in: the
    /// provider's callback target, and the browser's cookie.
    async fn sign_in(&self, redirect: Option<&str>) -> (String, String) {
        let started: Value = self.start_login(redirect).await.json().await.unwrap();
        let login_url = started["login_url"].as_str().unwrap();
        let target = login_url
            .strip_prefix("https://auth.narsor.example")
            .unwrap();
        let opened = self.get(LOGIN_HOST, target).await;
        let cookie = opened.headers()["set-cookie"].to_str().unwrap().to_string();
        for attribute in [
            "__Host-",
            "; Secure",
            "; HttpOnly",
            "; SameSite=Lax",
            "; Path=/",
        ] {
            assert!(cookie.contains(attribute), "{cookie}");
        }
        let provider = self.get_absolute(location(&opened)).await;
        let callback = location(&provider)
            .strip_prefix("https://auth.narsor.example")
            .unwrap()
            .to_string();
        (callback, cookie.split(';').next().unwrap().to_string())
    }

    async fn get_absolute(&self, url: &str) -> Response {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap()
    }

    async fn callback(&self, target: &str, cookie: &str) -> Response {
        self.request(reqwest::Method::GET, LOGIN_HOST, target)
            .header("Cookie", format!("other=1; {cookie}"))
            .send()
            .await
            .unwrap()
    }

    async fn redeem(&self, verifier: &str, code: &str) -> (StatusCode, Value) {
        self.post_form(
            "/v1/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("code_verifier", verifier),
            ],
        )
        .await
    }
}

fn location(response: &Response) -> &str {
    assert_eq!(response.status(), 302);
    response.headers()["location"].to_str().unwrap()
}

const LOOPBACK: &str = "http://127.0.0.1:8400/callback";

#[tokio::test]
async fn a_loopback_login_gives_the_program_tokens_once() {
    let gateway = Gateway::path_mode().await;

    let (callback, cookie) = gateway.sign_in(Some(LOOPBACK)).await;
    let delivered = gateway.callback(&callback, &cookie).await;

    let code = location(&delivered)
        .strip_prefix("http://127.0.0.1:8400/callback?code=")
        .and_then(|rest| rest.strip_suffix("&state=program-state"))
        .unwrap();
    let (status, tokens) = gateway.redeem(VERIFIER, code).await;
    assert_eq!(status, 200, "{tokens}");
    assert_eq!(tokens["refresh_token"], "refresh-1");
    assert!(tokens["access_token"].is_string());
    assert!(tokens.get("id_token").is_none());
    let (status, refused) = gateway.redeem(VERIFIER, code).await;
    assert_eq!(
        (status.as_u16(), &refused["error"]),
        (400, &json!("invalid_grant"))
    );
    let authorization = gateway.issuer.login().authorizations[0].clone();
    assert_eq!(authorization["scope"], "openid");
    assert_eq!(authorization["code_challenge_method"], "S256");
    assert_eq!(
        authorization["redirect_uri"],
        "https://auth.narsor.example/callback"
    );
}

#[tokio::test]
async fn the_sender_of_a_login_link_gets_no_token_from_it() {
    let gateway = Gateway::path_mode().await;

    let (callback, cookie) = gateway.sign_in(None).await;
    let page = gateway.callback(&callback, &cookie).await;

    // Only the victim's browser shows the code; the sender can but guess.
    let headers = page.headers().clone();
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    let page = page.text().await.unwrap();
    assert!(page.contains("send it to nobody"), "{page}");
    for _ in 0..4 {
        let (_, refused) = gateway.redeem(VERIFIER, "AAAA-AAAA").await;
        assert_eq!(refused["error"], "wrong_code");
    }
    let (_, refused) = gateway.redeem(VERIFIER, "AAAA-AAAA").await;
    assert_eq!(refused["error"], "invalid_grant");
    let code = page.split("class=\"code\">").nth(1).unwrap();
    let (_, refused) = gateway.redeem(VERIFIER, &code[..9]).await;
    assert_eq!(refused["error"], "invalid_grant");
}

#[tokio::test]
async fn forged_callbacks_and_foreign_redirects_are_refused() {
    let gateway = Gateway::path_mode().await;
    for uri in [
        "https://evil.example/callback",
        "http://127.0.0.1.evil.example:80/callback",
        "http://127.0.0.1:1@evil.example:1/callback",
        "http://evil.example:1\\@127.0.0.1/callback",
        "https://127.0.0.1:8400/callback",
        "http://127.0.0.1/callback",
        "http://127.0.0.1:8400/callback?next=1",
    ] {
        assert_eq!(gateway.start_login(Some(uri)).await.status(), 400, "{uri}");
    }

    let (callback, cookie) = gateway.sign_in(Some(LOOPBACK)).await;
    let forged = callback.replace("state=", "state=x");
    for (target, cookie) in [
        (forged.as_str(), cookie.as_str()),
        (&callback, ""),
        (&callback, "__Host-narsor-login-x=1"),
    ] {
        let response = gateway.callback(target, cookie).await;
        assert_eq!(response.status(), 400);
        assert!(response.headers().get("location").is_none());
    }
    // None of them ended the login of the right browser.
    assert_eq!(gateway.callback(&callback, &cookie).await.status(), 302);
}

#[tokio::test]
async fn an_unusable_secret_stops_only_the_login_and_is_never_shown() {
    // Every task of this test runs on this thread.
    let log = Log::default();
    let writer = log.clone();
    let _capture = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let gateway = Gateway::path_mode().await;
    for secret in [Some("wrong-secret"), None] {
        match secret {
            Some(secret) => std::fs::write(&gateway.secret_file, secret).unwrap(),
            None => std::fs::remove_file(&gateway.secret_file).unwrap(),
        }
        let (callback, cookie) = gateway.sign_in(None).await;
        let page = gateway.callback(&callback, &cookie).await;
        assert_eq!(page.status(), 502);
        let page = page.text().await.unwrap();
        assert!(page.contains("tell the administrator"), "{page}");
        assert!(!page.contains("secret"), "{page}");

        let (callback, cookie) = gateway.sign_in(Some(LOOPBACK)).await;
        let delivered = gateway.callback(&callback, &cookie).await;
        assert!(location(&delivered).contains("?error=server_error&state=program-state"));
        let instance = gateway.get("narsor.example", "/u/alice/x").await;
        assert_eq!(instance.text().await.unwrap(), "instance");
    }
    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("refuses the client: check the client id and secret"));
    assert!(logged.contains("cannot read the client secret"));
    for secret in ["wrong-secret", "provider-code-", VERIFIER] {
        assert!(!logged.contains(secret), "{logged}");
    }
    // A repaired secret needs no restart.
    std::fs::write(&gateway.secret_file, CLIENT_SECRET).unwrap();
    let (callback, cookie) = gateway.sign_in(None).await;
    assert_eq!(gateway.callback(&callback, &cookie).await.status(), 200);
}

/// What the gateway logs.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn an_id_token_without_the_nonce_gives_no_code() {
    let gateway = Gateway::path_mode().await;
    gateway.issuer.login().forgets_nonce = true;

    let (callback, cookie) = gateway.sign_in(Some(LOOPBACK)).await;
    let delivered = gateway.callback(&callback, &cookie).await;

    assert!(location(&delivered).contains("?error=server_error&"));
}

#[tokio::test]
async fn a_refusal_at_the_provider_reaches_the_program() {
    let gateway = Gateway::path_mode().await;
    gateway.issuer.login().denies = true;

    let (callback, cookie) = gateway.sign_in(Some(LOOPBACK)).await;
    let delivered = gateway.callback(&callback, &cookie).await;

    assert_eq!(
        location(&delivered),
        "http://127.0.0.1:8400/callback?error=access_denied&state=program-state"
    );
}

#[tokio::test]
async fn only_refreshes_are_relayed_and_only_with_their_token() {
    let gateway = Gateway::path_mode().await;

    let (status, refused) = gateway
        .post_form(
            "/v1/token",
            &[("grant_type", "client_credentials"), ("scope", "admin")],
        )
        .await;
    assert_eq!(
        (status.as_u16(), &refused["error"]),
        (400, &json!("unsupported_grant_type"))
    );
    assert!(gateway.issuer.login().token_forms.is_empty());

    let gateway = &gateway;
    let refresh = |token: &'static str| async move {
        gateway
            .post_form(
                "/v1/token",
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", token),
                    ("client_id", "another-client"),
                    ("scope", "openid offline_access"),
                ],
            )
            .await
    };
    let (status, tokens) = refresh("refresh-1").await;
    assert_eq!(status, 200, "{tokens}");
    let sent = gateway.issuer.login().token_forms[0].clone();
    assert_eq!(
        sent.into_iter().collect::<Vec<_>>(),
        [
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), "refresh-1".to_string()),
        ]
    );
    let (_, refused) = refresh("revoked").await;
    assert_eq!(refused["error"], "invalid_grant");
    // A busy provider must not look like an expired login.
    gateway.issuer.login().refresh_error =
        Some((StatusCode::TOO_MANY_REQUESTS, "temporarily_unavailable"));
    let (status, failed) = refresh("refresh-1").await;
    assert_eq!(
        (status.as_u16(), &failed["error"]),
        (502, &json!("server_error"))
    );
}

#[tokio::test]
async fn the_login_host_and_the_instances_stay_apart() {
    let gateway = Gateway::path_mode().await;
    for host in [LOGIN_HOST, "AUTH.narsor.example.:443"] {
        assert_eq!(
            gateway.get(host, "/u/alice/x").await.status(),
            404,
            "{host}"
        );
    }
    assert!(gateway.seen.lock().unwrap().is_empty());

    // The awake instance is not asked for the login configuration.
    let config: Value = gateway
        .get("narsor.example", "/u/alice/auth/v1/client-config")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        config["gateway_login"]["url"],
        "https://auth.narsor.example"
    );
    assert!(gateway.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_instance_with_the_login_hosts_name_closes_the_address() {
    let host_mode = ["--route-mode", "host", "--base-domain", "narsor.example"];
    let gateway = Gateway::start("auth", &host_mode).await;

    let response = gateway.get(LOGIN_HOST, "/").await;

    assert_eq!(response.status(), 503);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "login_host_conflict");
    assert_eq!(gateway.start_login(None).await.status(), 503);
    assert!(gateway.seen.lock().unwrap().is_empty());
}
