//! Shared error values and HTTP response decoding for API clients.

use std::time::Duration;

use narsor_protocol::api::RequestErrorResponse;
use serde::de::DeserializeOwned;

#[derive(Debug)]
pub enum ClientError {
    Unavailable(String),
    Unauthorized,
    Forbidden,
    Credential(String),
    /// The login store has no login for the server (`missing`), or its
    /// login has expired or was revoked: only a new sign-in gives a token.
    LoginNeeded {
        missing: bool,
        detail: String,
    },
    NotFound,
    Conflict,
    Refused {
        code: String,
        message: String,
    },
    /// The server could not answer right now (`503`). `retry_after` is the
    /// delay its `Retry-After` header asks for; `None` when the header is
    /// missing or is not a whole number of seconds.
    Degraded {
        code: String,
        message: String,
        retry_after: Option<Duration>,
    },
    Request {
        code: String,
        message: String,
    },
    Server(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(detail) => write!(f, "API unavailable: {detail}"),
            Self::Unauthorized => write!(f, "API rejected the request: bad token"),
            Self::Forbidden => write!(
                f,
                "API refused the request: not the owner of this installation, or not reached through its trusted proxy"
            ),
            Self::Credential(detail) | Self::LoginNeeded { detail, .. } => {
                write!(f, "no usable API token: {detail}")
            }
            Self::NotFound => write!(f, "API: not found"),
            Self::Conflict => write!(f, "API: conflict (409)"),
            Self::Refused { code, message } => write!(f, "API refused the request ({code}): {message}"),
            Self::Degraded { code, message, .. } => write!(f, "API could not answer ({code}): {message}"),
            Self::Request { code, message } => write!(f, "API request rejected ({code}): {message}"),
            Self::Server(detail) => write!(f, "API error: {detail}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl ClientError {
    /// `Some(retry_after)` when the gateway answered that it is waking the
    /// instance (`503 instance_waking`): the request was not forwarded, so
    /// any method may be sent again after the delay.
    pub fn waking(&self) -> Option<Option<Duration>> {
        match self {
            Self::Degraded {
                code, retry_after, ..
            } if code == narsor_protocol::internal::INSTANCE_WAKING_CODE => Some(*retry_after),
            _ => None,
        }
    }
}

/// The delay of a `Retry-After` header in whole seconds. A missing header,
/// an HTTP date or any other value gives `None`: the caller then backs off
/// as it does for an older server that sends no header.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

/// The error of a `503` answer: `Degraded` with its code, message and
/// `Retry-After`, or `Server` when the body is no error document.
pub async fn service_unavailable(response: reqwest::Response) -> ClientError {
    let retry_after = retry_after(response.headers());
    match response.json::<RequestErrorResponse>().await {
        Ok(error) => ClientError::Degraded {
            code: error.code,
            message: error.message,
            retry_after,
        },
        Err(_) => ClientError::Server("unexpected status 503".into()),
    }
}

pub async fn handle_json_response<T: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, ClientError> {
    use reqwest::StatusCode;

    match response.status() {
        StatusCode::OK | StatusCode::CREATED | StatusCode::ACCEPTED => response
            .json::<T>()
            .await
            .map_err(|error| ClientError::Server(error.to_string())),
        StatusCode::UNAUTHORIZED => Err(ClientError::Unauthorized),
        StatusCode::FORBIDDEN => Err(ClientError::Forbidden),
        StatusCode::NOT_FOUND => Err(ClientError::NotFound),
        StatusCode::CONFLICT => match response.json::<RequestErrorResponse>().await {
            Ok(error) => Err(ClientError::Refused {
                code: error.code,
                message: error.message,
            }),
            Err(_) => Err(ClientError::Conflict),
        },
        StatusCode::SERVICE_UNAVAILABLE => Err(service_unavailable(response).await),
        StatusCode::BAD_REQUEST => {
            let error = response
                .json::<RequestErrorResponse>()
                .await
                .map_err(|error| {
                    ClientError::Server(format!("invalid bad-request response: {error}"))
                })?;
            Err(ClientError::Request {
                code: error.code,
                message: error.message,
            })
        }
        status => Err(ClientError::Server(format!("unexpected status {status}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `503` answer as the control plane sends it, with the optional
    /// `Retry-After` header.
    fn unavailable(retry_after: Option<&str>, body: &str) -> reqwest::Response {
        let mut builder = http::Response::builder().status(503);
        if let Some(value) = retry_after {
            builder = builder.header("Retry-After", value);
        }
        reqwest::Response::from(builder.body(body.to_string()).unwrap())
    }

    const STORE_UNAVAILABLE: &str =
        r#"{"code":"store_unavailable","message":"the task store cannot be read"}"#;

    #[tokio::test]
    async fn a_503_carries_the_delay_of_its_retry_after_header() {
        let cases = [
            (Some("5"), Some(Duration::from_secs(5))),
            (Some(" 12 "), Some(Duration::from_secs(12))),
            // An older server sends no header; a date or junk is not read.
            (None, None),
            (Some("Wed, 21 Oct 2026 07:28:00 GMT"), None),
            (Some("soon"), None),
            (Some("-3"), None),
        ];
        for (header, expected) in cases {
            let result =
                handle_json_response::<serde_json::Value>(unavailable(header, STORE_UNAVAILABLE))
                    .await;
            match result {
                Err(ClientError::Degraded {
                    code, retry_after, ..
                }) => {
                    assert_eq!(code, "store_unavailable");
                    assert_eq!(retry_after, expected, "header {header:?}");
                }
                other => panic!("expected Degraded for {header:?}, got {other:?}"),
            }
        }
    }
}
