//! The instance server's internal routes, as the gateway calls them:
//! `GET /internal/v1/sleep-status` (with the gateway secret) and
//! `GET /internal/v1/ready`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures::StreamExt as _;
use narsor_protocol::internal::{SleepStatus, SLEEP_STATUS_PATH};

/// The readiness route of the internal listener.
pub const READY_PATH: &str = "/internal/v1/ready";

/// Longest one internal call may take.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Largest sleep status read; a status is a few hundred bytes.
const MAX_STATUS_BYTES: usize = 16 * 1024;

/// A failed internal call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceError {
    /// `401`: the secret changed; read it again.
    Unauthorized,
    /// Anything else: unreachable, another status, a body that is no status.
    Unreachable(String),
}

impl fmt::Display for InstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("the instance refused the gateway secret"),
            Self::Unreachable(message) => f.write_str(message),
        }
    }
}

/// The future of an [`InstanceApi`] call.
pub type InstanceFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The internal routes of the instance in a namespace.
pub trait InstanceApi: Send + Sync {
    /// The instance's sleep status.
    fn sleep_status<'a>(
        &'a self,
        namespace: &'a str,
        secret: &'a str,
    ) -> InstanceFuture<'a, Result<SleepStatus, InstanceError>>;
    /// Whether the instance's server serves requests.
    fn ready<'a>(&'a self, namespace: &'a str) -> InstanceFuture<'a, bool>;
}

/// The URL of the instance server in `namespace` on `port`, from the
/// `--upstream-template` (`{namespace}`, `{port}`).
pub fn instance_url(template: &str, namespace: &str, port: u16) -> String {
    template
        .replace("{namespace}", namespace)
        .replace("{port}", &port.to_string())
}

/// The internal routes over HTTP.
#[derive(Debug, Clone)]
pub struct HttpInstanceApi {
    http: reqwest::Client,
    template: String,
    port: u16,
}

impl HttpInstanceApi {
    /// Calls to `--upstream-template` on the internal port.
    pub fn new(template: impl Into<String>, internal_port: u16) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| format!("cannot build the HTTP client: {error}"))?;
        Ok(Self {
            http,
            template: template.into(),
            port: internal_port,
        })
    }

    fn url(&self, namespace: &str, path: &str) -> String {
        format!(
            "{}{path}",
            instance_url(&self.template, namespace, self.port)
        )
    }
}

impl InstanceApi for HttpInstanceApi {
    fn sleep_status<'a>(
        &'a self,
        namespace: &'a str,
        secret: &'a str,
    ) -> InstanceFuture<'a, Result<SleepStatus, InstanceError>> {
        Box::pin(async move {
            let unreachable =
                |error: &dyn fmt::Display| InstanceError::Unreachable(error.to_string());
            let response = self
                .http
                .get(self.url(namespace, SLEEP_STATUS_PATH))
                .bearer_auth(secret)
                .send()
                .await
                .map_err(|error| unreachable(&error))?;
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED {
                return Err(InstanceError::Unauthorized);
            }
            if !status.is_success() {
                return Err(InstanceError::Unreachable(format!(
                    "sleep status: HTTP {status}"
                )));
            }
            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|error| unreachable(&error))?;
                if body.len() + chunk.len() > MAX_STATUS_BYTES {
                    return Err(InstanceError::Unreachable("sleep status too large".into()));
                }
                body.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&body).map_err(|error| unreachable(&error))
        })
    }

    fn ready<'a>(&'a self, namespace: &'a str) -> InstanceFuture<'a, bool> {
        Box::pin(async move {
            self.http
                .get(self.url(namespace, READY_PATH))
                .send()
                .await
                .is_ok_and(|response| response.status() == reqwest::StatusCode::OK)
        })
    }
}
