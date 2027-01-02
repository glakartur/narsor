//! A secret value leaves no trace outside its store: it is set, listed and
//! removed through `narsor-cli`, the owner API of a served control plane and
//! a real controller on the in-memory cluster, once with success and once
//! with a refusal of the Kubernetes API. Then the value is in no log line,
//! output, error, response body or file of the server or the controller.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use clap::Parser as _;
use futures::future::BoxFuture;
use narsor::cli::{secret, Cli, Command};
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::{ApiClient, ClientError};
use narsor_catalog_client::{DeclaredSecret, Prompts, SetForm, SetRead};
use narsor_controller::kubernetes::manifest::KubernetesBackendConfig;
use narsor_controller_runtime::{Controller, ControllerConfig};
use narsor_engine::auth::{ControllerCredential, ControllerKey};
use narsor_engine::controller_protocol::{
    ControllerClient, CreateEnrollmentRequest, ProtocolService,
};
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{SecretChangeView, SecretRuntime, SecretValue, SecretsView};
use narsor_server::api::{start_with_services, ApiServices};
use narsor_web::catalog::CatalogueService;
use narsor_web::gateway::{Gateway, Upstream};
use narsor_web::settings::TokenMode;
use tokio::sync::oneshot;

use crate::catalogue_approval::{workflow, Computer, Instance, SetRepository};
use crate::kubernetes_support::{MockCluster, DELETE_CLASS};
use crate::set_editor::SET_URL;

const MARKER: &str = "MARKER-7c1d-secret";

/// Everything the `tracing` subscriber writes.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// The owner's secret routes of the served control plane; no catalogue is
/// approved, so it declares no secrets.
struct Served<'a>(&'a ApiClient);

impl secret::SecretApi for Served<'_> {
    fn control_secrets(&self) -> BoxFuture<'_, Result<SecretsView, ClientError>> {
        Box::pin(self.0.control_secrets())
    }

    fn control_set_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
        value: &'a SecretValue,
    ) -> BoxFuture<'a, Result<SecretChangeView, ClientError>> {
        Box::pin(self.0.control_set_secret(runtime, name, value))
    }

    fn control_remove_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
    ) -> BoxFuture<'a, Result<SecretChangeView, ClientError>> {
        Box::pin(self.0.control_remove_secret(runtime, name))
    }

    fn declared_secrets(&self) -> BoxFuture<'_, Result<Vec<DeclaredSecret>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// `narsor-cli secret ARGS…` with `stdin`: what it prints or the message it
/// fails with.
async fn cli(client: &ApiClient, args: &[&str], stdin: &str) -> String {
    let argv = ["narsor-cli", "secret"].iter().chain(args);
    let Command::Secret { command } = Cli::try_parse_from(argv).unwrap().command else {
        panic!("a secret command");
    };
    match secret::operate(&Served(client), command, &mut stdin.as_bytes()).await {
        Ok(text) => text,
        Err(error) => error.message,
    }
}

/// The body of one owner request sent by hand, as the server answered it.
async fn owner_call(
    method: reqwest::Method,
    url: &str,
    token: &str,
    body: Option<String>,
) -> String {
    let mut request = reqwest::Client::new()
        .request(method, url)
        .bearer_auth(token)
        .timeout(Duration::from_secs(40));
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body);
    }
    let response = request.send().await.expect("the server answers");
    format!("{} {}", response.status(), response.text().await.unwrap())
}

/// The paths of the files below `dir` whose bytes hold `needle`.
fn files_holding(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            found.extend(files_holding(&path, needle));
        } else if kind.is_file() {
            let bytes = fs::read(&path).unwrap_or_default();
            if bytes.windows(needle.len()).any(|window| window == needle) {
                found.push(path);
            }
        }
    }
    found
}

fn enroll(service: &ProtocolService) -> String {
    let code = service
        .create_enrollment(CreateEnrollmentRequest::default())
        .expect("enrollment code");
    let key = ControllerKey::generate();
    let enrolled = service
        .enroll(narsor_engine::auth::pop::signed_enrollment_request(
            &code.enrollment_code,
            &key,
        ))
        .expect("enroll");
    ControllerCredential::new(enrolled.controller_id, key).expose()
}

/// The served control plane with a real controller on the in-memory cluster.
struct Stack {
    root: PathBuf,
    service: Arc<ProtocolService>,
    server: narsor_server::api::ApiHandle,
    url: String,
    token: String,
    client: ApiClient,
    cluster: Arc<MockCluster>,
    stop: oneshot::Sender<()>,
    running: tokio::task::JoinHandle<()>,
}

fn capture_logs() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let logs = logs.clone();
            move || logs.clone()
        })
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

async fn stack(logs: &LogBuffer) -> Stack {
    let root = std::env::temp_dir().join(format!("narsor-secret-leak-{}", uuid::Uuid::new_v4()));
    let state = root.join("state");
    let scratch = root.join("cluster");
    fs::create_dir_all(&state).unwrap();
    let service = Arc::new(ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(&state)),
        crate::environment_support::seeded_resolver(&state),
    ));
    let server = start_with_services(ApiServices {
        control: Some(Arc::clone(&service)),
        ..ApiServices::default()
    })
    .await
    .expect("start the server");
    let url = format!("http://{}", server.addr());
    let token = server.token().to_string();
    let client = ApiClient::remote(&url, TokenSource::Static(token.clone())).unwrap();

    let cluster = MockCluster::start(&scratch, scratch.join("never-run"), false);
    let mut config = ControllerConfig::new(&url);
    config.poll_wait = Duration::from_secs(1);
    config.heartbeat_interval = Duration::from_secs(1);
    let controller = Controller::new(
        cluster.backend(KubernetesBackendConfig::new(DELETE_CLASS)),
        ControllerClient::new(&url, enroll(&service)),
        config,
    );
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(controller.run(async {
        let _ = stopped.await;
    }));
    // The server knows the store once the controller reported its backend.
    let mut ready = false;
    for _ in 0..100 {
        if client.control_secrets().await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ready, "the controller reports its backend: {}", logs.text());
    Stack {
        root,
        service,
        server,
        url,
        token,
        client,
        cluster,
        stop,
        running,
    }
}

impl Stack {
    async fn finish(self) -> (Arc<MockCluster>, PathBuf) {
        let _ = self.stop.send(());
        let _ = self.running.await;
        self.cluster.shutdown();
        drop(self.server);
        (self.cluster, self.root)
    }
}

/// Covers AE6.
#[tokio::test]
async fn a_secret_value_is_in_no_log_record_file_or_error() {
    let (logs, _guard) = capture_logs();
    let stack = stack(&logs).await;
    let (url, token, client, cluster) = (&stack.url, &stack.token, &stack.client, &stack.cluster);

    let set_url = format!("{url}/control/v1/secrets/runner/gitlab-token");
    let body = serde_json::json!({ "value": MARKER }).to_string();
    let mut texts = vec![
        cli(
            client,
            &["set", "gitlab-token", "--runtime", "runner"],
            &format!("{MARKER}\n"),
        )
        .await,
        cli(client, &["list"], "").await,
        cli(client, &["list", "--json"], "").await,
        owner_call(reqwest::Method::PUT, &set_url, token, Some(body.clone())).await,
        owner_call(
            reqwest::Method::GET,
            &format!("{url}/control/v1/secrets"),
            token,
            None,
        )
        .await,
    ];
    let stored = cluster.secret("narsor-task-secrets").expect("the store");
    texts.push(
        cli(
            client,
            &["remove", "gitlab-token", "--runtime", "runner"],
            "",
        )
        .await,
    );
    assert!(texts[0].contains("Stored secret"), "{texts:#?}");
    assert!(texts[1].contains("gitlab-token"), "{texts:#?}");

    cluster.refuse_secret_patch();
    texts.push(
        cli(
            client,
            &["set", "gitlab-token", "--runtime", "runner"],
            MARKER,
        )
        .await,
    );
    texts.push(owner_call(reqwest::Method::PUT, &set_url, token, Some(body)).await);
    assert!(texts[6].contains("kubectl"), "{texts:#?}");
    assert!(texts[7].starts_with("409"), "{texts:#?}");

    // The capture reaches the blocking threads where the server holds the
    // value (the claim of a request), so the checks below can fail.
    stack
        .service
        .run_blocking(|_| {
            tracing::info!("secret-leak probe on a blocking thread");
            Ok(())
        })
        .await
        .unwrap();
    assert!(logs
        .text()
        .contains("secret-leak probe on a blocking thread"));

    let (cluster, root) = stack.finish().await;
    assert_no_trace(&logs, &cluster, &root, &stored, &texts);
    let _ = fs::remove_dir_all(&root);
}

/// What a test may not find after a value went through: the value, and the
/// text that it is stored as, in the log, an answer, a request path or a file.
fn assert_no_trace(
    logs: &LogBuffer,
    cluster: &MockCluster,
    root: &Path,
    stored: &serde_json::Value,
    texts: &[String],
) {
    let encoded = base64::engine::general_purpose::STANDARD.encode(MARKER);
    assert_eq!(
        stored["data"]["gitlab-token"], encoded,
        "the store got the value"
    );
    let log = logs.text();
    for needle in [MARKER, encoded.as_str()] {
        assert!(!log.contains(needle), "the value is in the log:\n{log}");
        for text in texts {
            assert!(!text.contains(needle), "the value is in an answer: {text}");
        }
        for request in cluster.requests() {
            assert!(!request.path.contains(needle), "{request:?}");
        }
        assert_eq!(
            files_holding(root, needle.as_bytes()),
            Vec::<PathBuf>::new(),
            "the value is in a file"
        );
    }
}

/// Covers the set editor: a set is read and saved in a folder of the owner,
/// its masked field sends the value through the gateway of `narsor-web`, and
/// the value stays out of the catalogue folder, `catalog-sets.yaml`, the
/// client state, the log and every answer. The set shows `has_value` after
/// the save, and the entry holds the name of the credential only.
#[tokio::test]
async fn a_value_from_the_set_editor_is_in_no_file_of_the_catalogue_or_log() {
    let (logs, _guard) = capture_logs();
    let stack = stack(&logs).await;

    let computer_root = stack.root.join("computer");
    let instance = Arc::new(Instance::at(
        computer_root.clone(),
        &stack.url,
        &stack.token,
    ));
    let computer = Computer::at(
        &computer_root,
        "owner",
        "https://narsor.example.com",
        instance,
        None,
    );
    let client = ApiClient::remote(&stack.url, TokenSource::Static(stack.token.clone())).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let session = "session-token-of-the-leak-test";
    let gateway = Gateway::new(
        Upstream::fixed(client),
        TokenMode::Server,
        Some(session.to_string()),
        address.port(),
    )
    .with_catalogue(CatalogueService::new(computer.client.clone()));
    let app = gateway.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let route = format!("http://{address}/gateway/v1/catalog/secrets/runner/gitlab-token");
    let body = serde_json::json!({ "value": MARKER }).to_string();

    // The owner's folder of the set editor: its own catalogue server reads the
    // set, and the secrets come from the served control plane above.
    let repository = SetRepository::new(&stack.root);
    let editor = Computer::at(
        &stack.root,
        "editor",
        "https://narsor.example.com",
        Instance::start(stack.root.join("editor-server")).await,
        Some(repository),
    );
    editor.write("workflows/build.yaml", &workflow("build", 1));
    let form = SetForm {
        prefix: "team".to_string(),
        url: SET_URL.to_string(),
        git_ref: None,
        file: "narsor-set.yaml".to_string(),
        credentials: vec!["gitlab-token".to_string()],
        local_files: Default::default(),
    };
    let opened = editor.client.open_set(None).await.unwrap();
    let mut read = editor
        .client
        .read_set(&form, true, Prompts::Never)
        .await
        .unwrap();
    if let SetRead::Waiting(waiting) = &read {
        editor.client.agree_fetch(&form, &waiting.id).await.unwrap();
        read = editor
            .client
            .read_set(&form, true, Prompts::Never)
            .await
            .unwrap();
    }
    let SetRead::Read(preview) = read else {
        panic!("the consent was given");
    };
    let has_value = |view: &SecretsView| {
        preview
            .clone()
            .with_state(view)
            .secrets
            .into_iter()
            .find(|secret| secret.name.as_str() == "gitlab-token")
            .map(|secret| secret.has_value)
    };
    assert_eq!(
        has_value(&stack.client.control_secrets().await.unwrap()),
        Some(Some(false)),
        "the set lists the credential without a value"
    );

    let mut texts =
        vec![owner_call(reqwest::Method::PUT, &route, session, Some(body.clone())).await];
    assert!(texts[0].starts_with("200"), "{texts:#?}");
    let stored = stack
        .cluster
        .secret("narsor-task-secrets")
        .expect("the store");
    let view = stack.client.control_secrets().await.unwrap();
    assert!(
        format!("{view:?}").contains("gitlab-token"),
        "the value is stored: {view:?}"
    );

    editor
        .client
        .save_set(&form, true, &opened.stamp)
        .await
        .unwrap();
    let entry = fs::read_to_string(editor.folder.join("catalog-sets.yaml")).unwrap();
    assert!(
        entry.contains("team:") && entry.contains("gitlab-token"),
        "{entry}"
    );
    assert_eq!(
        has_value(&view),
        Some(Some(true)),
        "the saved set shows the value as stored"
    );

    stack.cluster.refuse_secret_patch();
    texts.push(owner_call(reqwest::Method::PUT, &route, session, Some(body)).await);
    assert!(texts[1].starts_with("409"), "{texts:#?}");
    assert!(texts[1].contains("kubectl"), "{texts:#?}");

    // The catalogue folder and the client state of the computer are inside
    // the root, which is searched below.
    let (cluster, root) = stack.finish().await;
    assert_no_trace(&logs, &cluster, &root, &stored, &texts);
    assert!(computer.folder.starts_with(&root));
    let _ = fs::remove_dir_all(&root);
}
