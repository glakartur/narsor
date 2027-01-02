use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use narsor::api::{ApiClient, CallFailure, ClientError, TokenSource};

/// A server on a free loopback port: `/control/v1/tasks/hang/timeline`
/// never answers, every other path is a `404`.
async fn stub() -> SocketAddr {
    let app = axum::Router::new().route(
        "/control/v1/tasks/hang/timeline",
        axum::routing::get(|| std::future::pending::<&'static str>()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

/// A loopback address where nothing listens.
async fn nothing_listening() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    address
}

type Seen = Arc<Mutex<Vec<CallFailure>>>;

fn observed(client: ApiClient) -> (ApiClient, Seen) {
    let seen: Seen = Arc::default();
    let sink = Arc::clone(&seen);
    let client = client.with_failure_observer(move |failure| {
        sink.lock().unwrap().push(failure.clone());
    });
    (client, seen)
}

fn only(seen: &Seen) -> CallFailure {
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    seen[0].clone()
}

#[tokio::test]
async fn a_request_that_times_out_is_told_with_its_cause_and_duration() {
    let (client, seen) = observed(ApiClient::new(stub().await, "token"));

    let error = client.control_timeline("hang").await.unwrap_err();

    assert!(matches!(error, ClientError::Unavailable(_)), "{error}");
    let failure = only(&seen);
    assert_eq!(failure.method, "GET");
    assert_eq!(failure.path, "/control/v1/tasks/hang/timeline");
    assert_eq!(failure.kind, "unavailable");
    assert!(
        failure.detail.to_lowercase().contains("timed out") && failure.detail.contains("[timeout]"),
        "{}",
        failure.detail
    );
    assert!(
        failure.elapsed >= Duration::from_millis(800),
        "{:?}",
        failure.elapsed
    );
}

#[tokio::test]
async fn a_refused_connection_is_told_and_the_caller_gets_the_same_error_as_without_an_observer() {
    let address = nothing_listening().await;
    let plain = ApiClient::new(address, "token");
    let (client, seen) = observed(plain.clone());

    let without = plain.control_tasks().await.unwrap_err();
    let with = client.control_tasks().await.unwrap_err();

    assert!(matches!(with, ClientError::Unavailable(_)), "{with}");
    assert_eq!(with.to_string(), without.to_string());
    let failure = only(&seen);
    assert_eq!(failure.kind, "unavailable");
    assert!(
        failure.detail.to_lowercase().contains("refused") && failure.detail.contains("[connect]"),
        "{}",
        failure.detail
    );
}

#[tokio::test]
async fn a_refusal_is_told_with_its_kind_and_the_path_without_the_query() {
    let (client, seen) = observed(ApiClient::new(stub().await, "token"));

    let error = client.control_events("t1", 5).await.unwrap_err();

    assert!(matches!(error, ClientError::NotFound), "{error}");
    let failure = only(&seen);
    assert_eq!(failure.kind, "not_found");
    assert_eq!(failure.path, "/control/v1/tasks/t1/events");
}

#[tokio::test]
async fn nothing_told_carries_the_token() {
    const TOKEN: &str = "s3cr3t-bearer-token";
    let remote = |address: SocketAddr| {
        ApiClient::remote(
            &format!("http://{address}"),
            TokenSource::Static(TOKEN.to_string()),
        )
        .expect("a loopback client")
    };
    let (refusing, refused) = observed(remote(stub().await));
    let (unreachable, unavailable) = observed(remote(nothing_listening().await));

    let _ = refusing.control_events("t1", 5).await;
    let _ = unreachable.control_tasks().await;

    for failure in [only(&refused), only(&unavailable)] {
        assert!(!format!("{failure:?}").contains(TOKEN), "{failure:?}");
    }
}

/// A gateway that answers `503 instance_waking` with `Retry-After: 1` for
/// the first `waking` requests, then the task list; it records the `Prefer`
/// header of every request.
async fn waking_gateway(waking: usize) -> (SocketAddr, Arc<Mutex<Vec<Option<String>>>>) {
    waking_gateway_after(waking, "1").await
}

/// [`waking_gateway`] with the `Retry-After` value `retry_after`.
async fn waking_gateway_after(
    waking: usize,
    retry_after: &'static str,
) -> (SocketAddr, Arc<Mutex<Vec<Option<String>>>>) {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    let prefers: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let seen = Arc::clone(&prefers);
    let answer = move |headers: HeaderMap| {
        let seen = Arc::clone(&seen);
        async move {
            let prefer = headers
                .get("prefer")
                .map(|value| value.to_str().unwrap().to_string());
            let count = {
                let mut seen = seen.lock().unwrap();
                seen.push(prefer);
                seen.len()
            };
            if count <= waking {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [
                        ("retry-after", retry_after),
                        ("content-type", "application/json"),
                    ],
                    r#"{"code":"instance_waking","message":"Waking the instance…"}"#,
                )
                    .into_response()
            } else {
                axum::Json(serde_json::json!({"tasks": [], "cursor": "c1"})).into_response()
            }
        }
    };
    let app = axum::Router::new()
        .route("/control/v1/tasks", axum::routing::get(answer.clone()))
        .route("/control/v1/events/stream", axum::routing::get(answer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (address, prefers)
}

fn remote_client(address: SocketAddr) -> ApiClient {
    ApiClient::remote(
        &format!("http://{address}"),
        TokenSource::Static("token".to_string()),
    )
    .expect("a loopback client")
}

#[tokio::test]
async fn a_waking_instance_is_retried_within_the_budget() {
    let (address, prefers) = waking_gateway(2).await;
    let told = Arc::new(Mutex::new(0));
    let counter = Arc::clone(&told);
    let client = remote_client(address).with_wake_retry(Duration::from_secs(30), move |_| {
        *counter.lock().unwrap() += 1;
    });

    client
        .control_tasks()
        .await
        .expect("the list after the wake");

    assert_eq!(*told.lock().unwrap(), 2);
    let prefers = prefers.lock().unwrap().clone();
    assert_eq!(prefers.len(), 3);
    assert!(
        prefers
            .iter()
            .all(|prefer| prefer.as_deref() == Some("wait=5")),
        "{prefers:?}"
    );

    let (address, _) = waking_gateway(usize::MAX).await;
    let short = remote_client(address).with_wake_retry(Duration::from_secs(1), |_| {});
    let error = short.control_tasks().await.unwrap_err();
    assert!(
        matches!(&error, ClientError::Degraded { code, .. } if code == "instance_waking"),
        "{error}"
    );
}

#[tokio::test]
async fn the_event_stream_reports_a_waking_instance() {
    use futures::StreamExt as _;
    let (address, _) = waking_gateway(usize::MAX).await;

    let mut stream = Box::pin(remote_client(address).stream_control_events(None, None));
    let first = stream.next().await.expect("one item").unwrap_err();

    assert_eq!(
        first.waking(),
        Some(Some(Duration::from_secs(1))),
        "{first}"
    );
}

#[tokio::test]
async fn a_zero_retry_after_still_waits_a_second() {
    let (address, prefers) = waking_gateway_after(2, "0").await;
    let client = remote_client(address).with_wake_retry(Duration::from_secs(30), |_| {});

    let started = std::time::Instant::now();
    client
        .control_tasks()
        .await
        .expect("the list after the wake");

    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(prefers.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn the_archived_list_outwaits_a_busy_server_and_the_active_list_does_not() {
    let app = axum::Router::new().route(
        "/control/v1/tasks",
        axum::routing::get(|| async {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            axum::Json(serde_json::json!({"tasks": [], "cursor": ""}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = ApiClient::new(address, "token");

    assert!(client.control_tasks_archived(true).await.is_ok());
    assert!(matches!(
        client.control_tasks_archived(false).await,
        Err(ClientError::Unavailable(_))
    ));
}

/// The server holds a secret request up to 30 s while the controller works,
/// and explains a refusal or a timeout in its own body: the client waits
/// for that answer and keeps the text.
#[tokio::test]
async fn secret_calls_wait_longer_than_the_server_and_keep_its_explanation() {
    use axum::http::StatusCode;
    use narsor_protocol::controller::{SecretRuntime, SecretValue};
    let app = axum::Router::new()
        .route(
            "/control/v1/secrets/runner/slow",
            axum::routing::put(|| async {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                axum::Json(serde_json::json!({
                    "runtime": "runner", "name": "slow", "store": "Secret ns/s"
                }))
            }),
        )
        .route(
            "/control/v1/secrets/runner/refused",
            axum::routing::put(|| async {
                (
                    StatusCode::CONFLICT,
                    axum::Json(serde_json::json!({
                        "code": "secret_refused",
                        "message": "the controller has no right; nothing changed",
                        "reason": "permission",
                        "kubectl": "kubectl -n ns patch secret s"
                    })),
                )
            }),
        )
        .route(
            "/control/v1/secrets/runner/late",
            axum::routing::delete(|| async {
                (
                    StatusCode::GATEWAY_TIMEOUT,
                    axum::Json(serde_json::json!({
                        "code": "secret_request_timed_out",
                        "message": "no controller took the request"
                    })),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = ApiClient::new(address, "token");
    let value = SecretValue::new("v".to_string());

    let stored = client
        .control_set_secret(SecretRuntime::Runner, "slow", &value)
        .await
        .expect("the slow answer is waited for");
    assert_eq!(stored.store, "Secret ns/s");

    let refused = client
        .control_set_secret(SecretRuntime::Runner, "refused", &value)
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, ClientError::Refused { code, message }
            if code == "secret_refused" && message.contains("kubectl -n ns patch secret s")),
        "{refused:?}"
    );

    let late = client
        .control_remove_secret(SecretRuntime::Runner, "late")
        .await
        .unwrap_err();
    assert!(
        matches!(&late, ClientError::Refused { code, message }
            if code == "secret_request_timed_out" && message == "no controller took the request"),
        "{late:?}"
    );
}
