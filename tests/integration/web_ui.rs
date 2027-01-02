//! `narsor-web` in front of a running `narsor-server`: the files of the
//! interface, the proxy of the owner API, and the guards of both token modes.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::ApiClient;
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};
use narsor_web::catalog::CatalogueService;
use narsor_web::gateway::{Gateway, Upstream};
use narsor_web::settings::TokenMode;
use reqwest::{redirect, Method, StatusCode};
use serde_json::{json, Value};

use crate::catalogue_approval::{
    fetch_set, fill_with_set, workflow, Computer, Instance, SetRepository, TempDir,
};

const SESSION: &str = "session-token-of-the-test";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-web-ui-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn server(root: &TempRoot) -> ApiHandle {
    let catalog = root.0.join("catalog");
    let state = root.0.join("state");
    fs::create_dir_all(&catalog).unwrap();
    fs::create_dir_all(&state).unwrap();
    let control = ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(&state)),
        crate::environment_support::seeded_resolver(&state),
    );
    start_with_services(ApiServices {
        control: Some(Arc::new(control)),
        ..ApiServices::default()
    })
    .await
    .expect("start the server")
}

/// `narsor-web` on an ephemeral loopback port in front of `server`.
async fn web(server: &ApiHandle, mode: TokenMode) -> SocketAddr {
    let access = (
        format!("http://{}", server.addr()),
        server.token().to_string(),
    );
    web_with(access, mode, None).await
}

/// `narsor-web` in front of the server at `(url, token)`, with the approval
/// of `catalogue`.
async fn web_with(
    (url, token): (String, String),
    mode: TokenMode,
    catalogue: Option<CatalogueService>,
) -> SocketAddr {
    // The client holds the server's real token in both modes, so the test
    // of the passthrough mode proves this token is never lent to a browser.
    let client = ApiClient::remote(&url, TokenSource::Static(token)).expect("a loopback client");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let session = (mode == TokenMode::Server).then(|| SESSION.to_string());
    let mut gateway = Gateway::new(Upstream::fixed(client), mode, session, address.port());
    if let Some(service) = catalogue {
        gateway = gateway.with_catalogue(service);
    }
    let app = gateway.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn the_interface_is_served_with_a_strict_policy() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);

    let page = http().get(format!("{base}/ui/")).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let policy = page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    let html = page.text().await.unwrap();
    assert!(html.contains(r#"<html lang="en">"#), "{html}");
    assert!(html.contains("loading"), "{html}");
    assert!(policy.contains("script-src 'self'"), "{policy}");
    assert!(!policy.contains("unsafe-inline"), "{policy}");

    let root_page = http().get(format!("{base}/")).send().await.unwrap();
    assert_eq!(root_page.status(), StatusCode::TEMPORARY_REDIRECT);

    let info: serde_json::Value = http()
        .get(format!("{base}/gateway/v1/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["token"], "server");
    server.shutdown().await;
}

#[tokio::test]
async fn the_server_mode_needs_the_session_token_and_keeps_the_servers_own() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let tasks = format!(
        "http://{}/control/v1/tasks?archived=false",
        web(&server, TokenMode::Server).await
    );

    let anonymous = http().get(&tasks).send().await.unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    // The server's token is not the session token: a browser that somehow
    // learned it still gets nothing through narsor-web.
    let servers = http()
        .get(&tasks)
        .bearer_auth(server.token())
        .send()
        .await
        .unwrap();
    assert_eq!(servers.status(), StatusCode::UNAUTHORIZED);

    let session = http()
        .get(&tasks)
        .bearer_auth(SESSION)
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), StatusCode::OK);
    let body: serde_json::Value = session.json().await.unwrap();
    assert_eq!(body["tasks"], serde_json::json!([]));
    server.shutdown().await;
}

#[tokio::test]
async fn another_site_and_dns_rebinding_are_refused_in_the_server_mode() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let address = web(&server, TokenMode::Server).await;
    let tasks = format!("http://{address}/control/v1/tasks");

    let rebound = http()
        .get(&tasks)
        .header("host", format!("evil.example:{}", address.port()))
        .bearer_auth(SESSION)
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), StatusCode::FORBIDDEN);

    let cross_site = http()
        .post(format!("http://{address}/control/v1/tasks"))
        .header("origin", "https://evil.example")
        .bearer_auth(SESSION)
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);
    server.shutdown().await;
}

#[tokio::test]
async fn only_the_routes_of_the_interface_go_through() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);

    for path in ["/auth/v1/claim", "/executions", "/control/v1"] {
        let answer = http()
            .get(format!("{base}{path}"))
            .bearer_auth(SESSION)
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn the_passthrough_mode_sends_the_browsers_token_unchanged() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let tasks = format!(
        "http://{}/control/v1/tasks",
        web(&server, TokenMode::Passthrough).await
    );

    // No header of its own: refused, although the client of narsor-web
    // holds the server's token.
    let anonymous = http().get(&tasks).send().await.unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let wrong = http()
        .get(&tasks)
        .bearer_auth("not-the-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let owner = http()
        .get(&tasks)
        .bearer_auth(server.token())
        .send()
        .await
        .unwrap();
    assert_eq!(owner.status(), StatusCode::OK);
    server.shutdown().await;
}

/// The text of a file of the interface, as `narsor-web` serves it.
async fn served(base: &str, path: &str) -> String {
    let answer = http().get(format!("{base}{path}")).send().await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK, "{path}");
    answer.text().await.unwrap()
}

#[tokio::test]
async fn the_diff_lines_have_a_red_and_a_green_background() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);

    let css = served(&base, "/ui/styles.css").await;

    for (class, variable) in [
        (".line-removed", "--line-removed-bg"),
        (".line-added", "--line-added-bg"),
    ] {
        let rule = css
            .lines()
            .find(|line| line.starts_with(class))
            .unwrap_or_else(|| panic!("no rule for {class}"));
        assert!(
            rule.contains(&format!("background: var({variable})")),
            "{rule}"
        );
        // One value for the light and one for the dark theme.
        let defined = css.matches(&format!("{variable}:")).count();
        assert_eq!(defined, 2, "{variable}");
    }
}

#[tokio::test]
async fn the_queues_view_is_served_with_its_route_and_texts() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);

    // The page module, reached from the shell and its address
    // (`#/automations`; the old `#/queues` still leads there).
    let app = served(&base, "/ui/js/ui/app.js").await;
    assert!(
        app.contains("from './queues.js'"),
        "app.js imports the queues view"
    );
    let store = served(&base, "/ui/js/store.js").await;
    assert!(
        store.contains("#/automations") && store.contains("case 'queues'"),
        "store.js knows the automations route and the old queues one"
    );

    // The queues are catalogue files: the view reads them and changes nothing.
    let queues = served(&base, "/ui/js/ui/queues.js").await;
    for text in [
        "Automations",
        "Catalogue files that did not load",
        "Problems in the queue file",
    ] {
        assert!(queues.contains(text), "queues.js lacks {text:?}");
    }
    for text in ["New observer", "Approve", "Pause", "Remove"] {
        assert!(!queues.contains(text), "queues.js still has {text:?}");
    }
    // R21: the one icon of a task on a queue.
    let list = served(&base, "/ui/js/ui/tasklist.js").await;
    assert!(
        list.contains("queueEntryMark"),
        "the task list shows the queue icon"
    );

    let api = served(&base, "/ui/js/api.js").await;
    assert!(
        api.contains("/control/v1/observer-queues"),
        "api.js reads the queues"
    );
    assert!(
        !api.contains("/control/v1/observers"),
        "api.js still calls the removed observer routes"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn the_queue_reads_go_through_and_the_observer_management_routes_are_gone() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);
    let control = |path: &str| format!("{base}/control/v1/{path}");

    let empty: serde_json::Value = http()
        .get(control("observer-queues"))
        .bearer_auth(SESSION)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["queues"], serde_json::json!([]));

    let created = http()
        .post(control("observers"))
        .bearer_auth(SESSION)
        .json(&serde_json::json!({
            "name": "gitlab-mr", "queue": "mr-review",
            "mode": "on_episodes", "interval_secs": 300
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::NOT_FOUND);
    server.shutdown().await;
}

#[tokio::test]
async fn the_catalog_sets_address_leads_to_the_catalogue() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);

    // The sets are a pane of the catalogue: the page of its own is gone and
    // its old address opens the catalogue.
    let app = served(&base, "/ui/js/ui/app.js").await;
    assert!(!app.contains("sets.js"), "app.js has no page of sets");
    let store = served(&base, "/ui/js/store.js").await;
    assert!(
        store.contains("case 'catalog-sets': return { page: 'catalogue' };"),
        "store.js sends the old address to the catalogue"
    );
    let page = http()
        .get(format!("{base}/ui/js/ui/sets.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::NOT_FOUND);

    // The gateway passes the read to the server, which has no such route any
    // more. It does not pass the update.
    let read = http()
        .get(format!("{base}/control/v1/catalog-sets"))
        .bearer_auth(SESSION)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::NOT_FOUND);
    let update = http()
        .post(format!("{base}/control/v1/catalog-sets/update"))
        .json(&json!({ "prefix": "team" }))
        .bearer_auth(SESSION)
        .send()
        .await
        .unwrap();
    assert_eq!(update.status(), StatusCode::NOT_FOUND);
    server.shutdown().await;
}

#[tokio::test]
async fn the_task_egress_page_is_served_and_its_reads_go_through() {
    let root = TempRoot::new();
    let server = server(&root).await;
    let base = format!("http://{}", web(&server, TokenMode::Server).await);

    let app = served(&base, "/ui/js/ui/app.js").await;
    assert!(
        app.contains("from './egress.js'"),
        "app.js imports the page"
    );
    let store = served(&base, "/ui/js/store.js").await;
    assert!(
        store.contains("#/task-egress"),
        "store.js knows its address"
    );
    let page = served(&base, "/ui/js/ui/egress.js").await;
    assert!(page.contains("The egress filter applies only to tasks on Kubernetes."));
    let info = served(&base, "/ui/js/ui/tabs/info.js").await;
    assert!(
        info.contains("taskEgressAttempts"),
        "the Info tab reads the task's attempts"
    );

    // The settings and the blocked attempts reach the server.
    for path in ["task-egress", "task-egress/attempts?task=task-1"] {
        let read = http()
            .get(format!("{base}/control/v1/{path}"))
            .bearer_auth(SESSION)
            .send()
            .await
            .unwrap();
        assert_eq!(read.status(), StatusCode::OK, "{path}");
    }
    server.shutdown().await;
}

// ---------------------------------------------------------------------
// The approval of the catalogue
// ---------------------------------------------------------------------

/// A computer of the owner with its `narsor-web`, in front of a real server.
struct Owner {
    computer: Computer,
    instance: Arc<Instance>,
    repository: Arc<SetRepository>,
    service: CatalogueService,
    /// The routes of the approval.
    base: String,
    _root: TempDir,
}

/// What `narsor-web` answered: the status, and the JSON or `null`.
type Answered = (StatusCode, Value);

impl Owner {
    async fn new(mode: TokenMode) -> Self {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let repository = SetRepository::new(&root.0);
        let computer = Computer::at(
            &root.0,
            "owner",
            "https://narsor.example.com",
            instance.clone(),
            Some(repository.clone()),
        );
        let service = CatalogueService::new(computer.client.clone());
        let web = web_with(instance.access(), mode, Some(service.clone())).await;
        Self {
            computer,
            instance,
            repository,
            service,
            base: format!("http://{web}/gateway/v1/catalog"),
            _root: root,
        }
    }

    async fn ask(&self, method: Method, route: &str, body: Option<Value>) -> Answered {
        let mut request = http()
            .request(method, format!("{}{route}", self.base))
            .bearer_auth(SESSION);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let answer = request.send().await.unwrap();
        let status = answer.status();
        (status, answer.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, route: &str) -> Value {
        let (status, body) = self.ask(Method::GET, route, None).await;
        assert_eq!(status, StatusCode::OK, "{route}: {body}");
        body
    }

    async fn post(&self, route: &str, body: Value) -> Answered {
        self.ask(Method::POST, route, Some(body)).await
    }

    /// The id of the present proposal without the choices `without`.
    async fn proposal(&self, without: &str) -> Value {
        self.get(&format!("?without={without}")).await["proposal"]["id"].clone()
    }

    async fn approve_present(&self) {
        let body = json!({ "proposal": self.proposal("").await, "without": [], "consents": [] });
        assert_eq!(
            self.post("/approve", body).await.0,
            StatusCode::ACCEPTED,
            "the approval starts"
        );
        self.computer.client.wait_job().await;
    }
}

/// Every route of the approval, with a body that it would take.
fn catalogue_routes() -> Vec<(Method, &'static str, Value)> {
    let approval = json!({ "proposal": "x", "without": [], "consents": [] });
    let unsent = json!({ "built_at": "2026-12-22T10:00:00Z" });
    let version = json!({ "expected": { "number": 1, "manifest_digest": "sha256:x" } });
    vec![
        (Method::GET, "", Value::Null),
        (Method::GET, "/status", Value::Null),
        (Method::GET, "/job", Value::Null),
        (Method::GET, "/note", Value::Null),
        (Method::GET, "/branches?repository=team/app", Value::Null),
        (Method::GET, "/restore", Value::Null),
        (
            Method::POST,
            "/address",
            json!({ "known": "a", "now": "b" }),
        ),
        (Method::POST, "/check", json!({})),
        (
            Method::POST,
            "/consents",
            json!({ "without": [], "consents": ["x"] }),
        ),
        (
            Method::POST,
            "/skip",
            json!({ "proposal": "x", "without": [], "choice": "runtime-runner" }),
        ),
        (Method::POST, "/approve", approval),
        (Method::POST, "/cancel", json!({})),
        (Method::POST, "/unsent/send", unsent.clone()),
        (Method::POST, "/unsent/discard", unsent),
        (Method::POST, "/merge", json!({})),
        (Method::POST, "/download", json!({})),
        (Method::POST, "/example", json!({})),
        (
            Method::POST,
            "/resolve",
            json!({ "item": "workflow/build" }),
        ),
        (Method::POST, "/restore", version),
        (
            Method::POST,
            "/repositories",
            json!({ "id": "app", "remote": "https://git.example/app.git" }),
        ),
        (Method::DELETE, "/repositories/app", Value::Null),
        (Method::POST, "/sets/open", json!({})),
        (
            Method::POST,
            "/sets/read",
            json!({ "form": set_form("team"), "is_new": true }),
        ),
        (
            Method::POST,
            "/sets/consent",
            json!({ "form": set_form("team"), "consent": "x" }),
        ),
        (
            Method::POST,
            "/sets/save",
            json!({ "form": set_form("team"), "is_new": true, "stamp": "no file" }),
        ),
        (
            Method::PUT,
            "/secrets/runner/gitlab-token",
            json!({ "value": "x" }),
        ),
    ]
}

/// The form of a set `prefix` of the test repository.
fn set_form(prefix: &str) -> Value {
    json!({
        "prefix": prefix,
        "url": "https://git.example.com/team/catalog.git",
        "file": "narsor-set.yaml",
    })
}

#[tokio::test]
async fn no_catalogue_route_does_anything_for_a_stranger_or_another_site() {
    let owner = Owner::new(TokenMode::Server).await;
    let (_, servers_token) = owner.instance.access();
    for (method, route, body) in catalogue_routes() {
        let url = format!("{}{route}", owner.base);
        let request = || http().request(method.clone(), &url).json(&body);
        for (asked, expected) in [
            (request(), StatusCode::UNAUTHORIZED),
            (request().bearer_auth("wrong"), StatusCode::UNAUTHORIZED),
            (
                request().bearer_auth(&servers_token),
                StatusCode::UNAUTHORIZED,
            ),
            (
                request()
                    .bearer_auth(SESSION)
                    .header("origin", "https://evil.example"),
                StatusCode::FORBIDDEN,
            ),
            (
                request()
                    .bearer_auth(SESSION)
                    .header("host", "evil.example"),
                StatusCode::FORBIDDEN,
            ),
        ] {
            let status = asked.send().await.unwrap().status();
            assert_eq!(status, expected, "{method} {route}");
        }
    }
    assert_eq!(owner.get("/job").await, Value::Null);
    assert_eq!(owner.repository.fetches(), 0);
    assert!(
        !owner.computer.folder.exists(),
        "no example, no download and no repository was written"
    );
}

#[tokio::test]
async fn the_passthrough_mode_has_no_catalogue_route_and_passes_no_write_on() {
    let owner = Owner::new(TokenMode::Passthrough).await;
    let (_, servers_token) = owner.instance.access();
    let ask = |method: Method, url: String, body: Value| {
        let request = http().request(method, url).json(&body);
        request.bearer_auth(&servers_token).send()
    };
    for (method, route, body) in catalogue_routes() {
        let url = format!("{}{route}", owner.base);
        let answer = ask(method.clone(), url, body).await.unwrap();
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{method} {route}");
    }
    assert!(!owner.computer.folder.exists());

    let control = owner
        .base
        .replace("/gateway/v1/catalog", "/control/v1/catalogue");
    let read = ask(Method::GET, control.clone(), Value::Null)
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK, "the active version is shown");
    let secrets = owner
        .base
        .replace("/gateway/v1/catalog", "/control/v1/secrets");
    let put = ask(
        Method::PUT,
        format!("{secrets}/runner/gitlab-token"),
        json!({ "value": "x" }),
    );
    assert_eq!(
        put.await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "a secret is given through the catalogue routes only"
    );
    for route in ["/versions", "/restore", "//versions", "/%76ersions"] {
        let write = ask(Method::POST, format!("{control}{route}"), json!({}));
        assert_eq!(
            write.await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "{route}"
        );
    }
}

#[tokio::test]
async fn an_approval_takes_only_what_the_page_showed() {
    let owner = Owner::new(TokenMode::Server).await;
    fill_with_set(&owner.computer);
    // The set was never fetched, so it stays out.
    owner.computer.write(
        "runtime/runtime-runner.yaml",
        "base: debian:trixie-slim\ncomponents: [tool]\n",
    );
    let shown = owner.get("?without=team").await;
    let consents: Vec<&Value> = shown["proposal"]["waiting"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|waiting| waiting["blocks_approval"] == true)
        .map(|waiting| &waiting["id"])
        .collect();
    assert_eq!(consents.len(), 1, "the scripts of one component");
    let id = shown["proposal"]["id"].clone();
    let with = |id: &Value, without: Value, consents: Value| json!({ "proposal": id, "without": without, "consents": consents });

    let whole = with(&id, json!(["team"]), json!(consents));
    let mut large = whole.clone();
    large["consents"] = json!(["x".repeat(70_000)]);
    let mut extra = whole.clone();
    extra["agree_to_all"] = json!(true);
    for (name, body, status, code) in [
        (
            "without its consent",
            with(&id, json!(["team"]), json!([])),
            StatusCode::UNPROCESSABLE_ENTITY,
            json!("catalog_refused"),
        ),
        (
            "with another selection",
            with(&id, json!([]), json!(consents)),
            StatusCode::CONFLICT,
            json!("catalog_changed"),
        ),
        (
            "with a consent that was not shown",
            with(&id, json!(["team"]), json!([consents[0], "sha256:other"])),
            StatusCode::CONFLICT,
            json!("catalog_changed"),
        ),
        (
            "to everything",
            with(&id, json!(["team"]), json!("all")),
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Null,
        ),
        (
            "with an unknown field",
            extra,
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Null,
        ),
        (
            "that is too large",
            large,
            StatusCode::PAYLOAD_TOO_LARGE,
            Value::Null,
        ),
    ] {
        let (answered, body) = owner.post("/approve", body).await;
        assert_eq!((answered, &body["code"]), (status, &code), "{name}");
    }

    owner
        .computer
        .write("workflows/build.yaml", &workflow("build", 2));
    let (status, body) = owner.post("/approve", whole).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("catalog_changed"))
    );
    assert_eq!(owner.get("/job").await, Value::Null, "nothing started");

    let present = with(
        &owner.proposal("team").await,
        json!(["team"]),
        json!(consents),
    );
    assert_eq!(
        owner.post("/approve", present).await.0,
        StatusCode::ACCEPTED
    );
    owner.computer.client.wait_job().await;
    assert_eq!(owner.get("/job").await["result"]["result"], "approved");
    assert_eq!(owner.instance.active().await.number, 1);
}

/// The row of `choice` in the overview that the page reads.
fn row<'a>(overview: &'a Value, choice: &str) -> &'a Value {
    let rows = overview["sources"]
        .as_array()
        .expect("the rows of the sources");
    rows.iter()
        .find(|row| row["choice"] == choice)
        .unwrap_or_else(|| panic!("no row {choice}: {overview}"))
}

#[tokio::test]
async fn a_check_from_the_page_fetches_only_its_set_and_refuses_a_runtime() {
    let owner = Owner::new(TokenMode::Server).await;
    fill_with_set(&owner.computer);
    fetch_set(&owner.computer).await;
    let fetched = owner.repository.fetched_sets().len();

    let (refused, _) = owner.post("/check?source=runtime-runner", json!({})).await;
    let (checked, _) = owner.post("/check?source=team", json!({})).await;

    assert_eq!(refused, StatusCode::BAD_REQUEST);
    assert_eq!(checked, StatusCode::OK);
    assert_eq!(owner.repository.fetched_sets()[fetched..], ["team"]);
    let overview = owner.get("").await;
    let time = |at: &Value| {
        at.as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    };
    let whole = time(&overview["last_check"]["at"]);
    assert!(time(&row(&overview, "team")["last_check"]["at"]) > whole);
    assert_eq!(time(&row(&overview, "own")["last_check"]["at"]), whole);
}

#[tokio::test]
async fn a_page_limited_to_one_set_reads_and_approves_only_that_set() {
    let owner = Owner::new(TokenMode::Server).await;
    fill_with_set(&owner.computer);
    fetch_set(&owner.computer).await;
    owner.computer.approve_all().await;
    let before = owner.instance.active().await.content;
    owner
        .computer
        .write("workflows/build.yaml", &workflow("build", 2));
    crate::catalogue_approval::write(
        &owner.repository.dir,
        "flows/review.yaml",
        &workflow("review", 2),
    );
    owner.repository.commit();
    owner
        .computer
        .client
        .check(narsor_catalog_client::Prompts::Never)
        .await
        .unwrap();

    let (both, _) = owner.ask(Method::GET, "?only=team&without=own", None).await;
    let limited = owner.get("?only=team").await;

    assert_eq!(both, StatusCode::BAD_REQUEST);
    let proposal = &limited["proposal"];
    let upstream = proposal["upstream"].as_array().unwrap();
    assert!(!upstream.is_empty() && upstream.iter().all(|news| news["is_selected"] == false));
    let only = narsor_catalog_client::Selection::only(&"team".parse().unwrap());
    let read = owner
        .computer
        .client
        .refresh(&only)
        .await
        .unwrap()
        .proposal
        .unwrap();
    assert_eq!(proposal["id"], json!(read.id));
    let body = json!({ "proposal": proposal["id"], "only": "team", "consents": [] });
    assert_eq!(owner.post("/approve", body).await.0, StatusCode::ACCEPTED);
    owner.computer.client.wait_job().await;
    let after = owner.instance.active().await.content;
    let build = "workflows/build.yaml";
    assert_eq!(
        after.files[build], before.files[build],
        "the own item stays"
    );
    let review = "sets/team/workflows/review.yaml";
    assert_ne!(after.files[review], before.files[review]);
}

#[tokio::test]
async fn a_new_page_shows_the_running_approval_and_the_end_of_narsor_web_stops_it() {
    let owner = Owner::new(TokenMode::Server).await;
    owner
        .computer
        .write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");
    owner.computer.hold_builds(true);
    let body = json!({ "proposal": owner.proposal("").await, "without": [], "consents": [] });
    let (status, _) = owner.post("/approve", body.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // The request of the first page is over; each request is a new page.
    let mut view = owner.computer.client.follow_job().unwrap();
    view.wait_for(|job| !job.output.is_empty()).await.unwrap();
    let job = owner.get("").await["job"].clone();
    assert_eq!(job["step"], "images");
    assert_eq!(job["can_cancel"], true);
    assert_eq!(owner.get("/job").await, job);
    let (status, refused) = owner.post("/approve", body).await;
    assert_eq!(
        (status, &refused["code"]),
        (StatusCode::CONFLICT, &json!("catalog_busy"))
    );

    owner.service.shutdown().await;
    assert_eq!(owner.get("/job").await["result"]["result"], "cancelled");
}

#[tokio::test]
async fn an_old_page_acts_on_nothing_that_it_did_not_show() {
    let owner = Owner::new(TokenMode::Server).await;
    owner
        .computer
        .write("workflows/wf.yaml", &workflow("wf", 1));
    owner.approve_present().await;
    owner
        .computer
        .write("workflows/wf.yaml", &workflow("wf", 2));
    owner.approve_present().await;

    let mut expected = owner.get("/restore").await["expected"].clone();
    for (route, body) in catalogue_routes()
        .into_iter()
        .filter(|(method, _, _)| *method == Method::POST)
        .filter(|(_, route, _)| {
            [
                "/address",
                "/skip",
                "/unsent/send",
                "/unsent/discard",
                "/restore",
            ]
            .contains(route)
        })
        .map(|(_, route, body)| (route, body))
    {
        let (status, body) = owner.post(route, body).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::CONFLICT, &json!("catalog_changed")),
            "{route}"
        );
    }
    assert_eq!(owner.instance.active().await.number, 2);

    let (status, _) = owner
        .post("/restore", json!({ "expected": expected.take() }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(owner.instance.active().await.number, 3);
}

#[tokio::test]
async fn a_repository_changes_only_the_folder_and_waits_for_an_approval() {
    let owner = Owner::new(TokenMode::Server).await;
    let repository = json!({ "id": "app", "remote": "https://git.example/app.git" });
    let (status, _) = owner.post("/repositories", repository.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "no folder");

    owner
        .computer
        .write("workflows/wf.yaml", &workflow("wf", 1));
    owner.approve_present().await;
    assert_eq!(owner.get("/note").await, Value::Null);
    let (status, _) = owner.post("/repositories", repository).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(owner.get("/note").await["items"], json!(["repository/app"]));
    assert_eq!(owner.instance.active().await.number, 1);

    // Its branches are for the server to list: this route is only for sets.
    let (status, _) = owner
        .ask(Method::GET, "/branches?repository=app", None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let removed = owner.ask(Method::DELETE, "/repositories/app", None).await;
    assert_eq!(removed.0, StatusCode::OK);
    assert_eq!(owner.get("/note").await, Value::Null);
}

// ---------------------------------------------------------------------
// The set editor
// ---------------------------------------------------------------------

#[tokio::test]
async fn the_set_editor_refuses_a_prefix_of_the_owner_and_names_the_field() {
    let owner = Owner::new(TokenMode::Server).await;
    owner
        .computer
        .write("workflows/wf.yaml", &workflow("wf", 1));
    let (status, opened) = owner.post("/sets/open", json!({})).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = owner
        .post(
            "/sets/save",
            json!({ "form": set_form("local"), "is_new": true, "stamp": opened["stamp"] }),
        )
        .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "catalog_fields");
    assert_eq!(body["fields"][0]["field"], "prefix");
    assert!(!owner.computer.folder.join("catalog-sets.yaml").exists());
}

#[tokio::test]
async fn a_set_from_the_page_is_read_after_the_consent_and_saved() {
    let owner = Owner::new(TokenMode::Server).await;
    owner
        .computer
        .write("workflows/wf.yaml", &workflow("wf", 1));
    let (_, opened) = owner.post("/sets/open", json!({})).await;
    let form = json!({ "form": set_form("team"), "is_new": true });

    let (status, waiting) = owner.post("/sets/read", form.clone()).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(waiting["waiting"]["kind"], "fetch_repository");
    assert_eq!(owner.repository.fetches(), 0);
    let consent = json!({ "form": set_form("team"), "consent": waiting["waiting"]["id"] });
    assert_eq!(
        owner.post("/sets/consent", consent).await.0,
        StatusCode::NO_CONTENT
    );
    let (status, read) = owner.post("/sets/read", form.clone()).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["slots"], json!([]));
    assert_eq!(owner.repository.fetches(), 1);

    let save = json!({ "form": set_form("team"), "is_new": true, "stamp": opened["stamp"] });
    let (status, saved) = owner.post("/sets/save", save).await;

    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["prefix"], "team");
    let file = std::fs::read_to_string(owner.computer.folder.join("catalog-sets.yaml")).unwrap();
    assert!(file.contains("team:"), "{file}");
    let overview = owner.get("").await;
    let team = row(&overview, "team");
    assert_eq!(team["is_registered"], true);
    assert_ne!(team["mark"], "up_to_date", "the set is not approved");
}

#[tokio::test]
async fn a_save_with_an_old_stamp_is_refused_and_keeps_the_file_as_it_is() {
    let owner = Owner::new(TokenMode::Server).await;
    owner
        .computer
        .write("workflows/wf.yaml", &workflow("wf", 1));
    let (_, opened) = owner.post("/sets/open", json!({})).await;
    let form = json!({ "form": set_form("team"), "is_new": true });
    let (_, waiting) = owner.post("/sets/read", form.clone()).await;
    owner
        .post(
            "/sets/consent",
            json!({ "form": set_form("team"), "consent": waiting["waiting"]["id"] }),
        )
        .await;
    owner.post("/sets/read", form).await;
    owner
        .computer
        .write("catalog-sets.yaml", "# written by hand\nsets: {}\n");

    let (status, body) = owner
        .post(
            "/sets/save",
            json!({ "form": set_form("team"), "is_new": true, "stamp": opened["stamp"] }),
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "catalog_changed");
    let file = std::fs::read_to_string(owner.computer.folder.join("catalog-sets.yaml")).unwrap();
    assert_eq!(file, "# written by hand\nsets: {}\n");
}

#[tokio::test]
async fn a_secret_from_the_page_goes_to_the_server_and_has_its_own_size_limit() {
    let owner = Owner::new(TokenMode::Server).await;
    // The server of this test has no controller, so it cannot choose a store:
    // its own refusal comes back, and no value with it.
    let (status, refused) = owner
        .ask(
            Method::PUT,
            "/secrets/runner/gitlab-token",
            Some(json!({ "value": "MARKER-web-secret" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "controller_unavailable");
    assert!(!refused.to_string().contains("MARKER-web-secret"));

    let (status, bad) = owner
        .ask(
            Method::PUT,
            "/secrets/everyone/gitlab-token",
            Some(json!({ "value": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    let large = json!({ "value": "x".repeat(300 * 1024) });
    let (status, _) = owner
        .ask(Method::PUT, "/secrets/runner/gitlab-token", Some(large))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    // The other routes keep the small limit.
    let (status, _) = owner
        .post("/sets/open", json!({ "prefix": "x".repeat(70_000) }))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}
