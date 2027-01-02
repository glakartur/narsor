//! The loopback redirect listener of the authorization code flow.
//!
//! It answers every request that is not the callback with `404` and keeps
//! waiting (a browser asks for `/favicon.ico`, prefetches…). The callback
//! with this login's `state` ends the login: with the code, or — on a
//! provider `error` — with [`LoginError::Denied`]. A callback with another
//! `state` (a stale tab, another local program) gets `400` and the wait
//! goes on.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::Url;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{printable, LoginError};

/// The most of a request head the listener reads.
const MAX_HEAD: usize = 8 * 1024;
/// How long one connection may take to send its head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);

const DONE_PAGE: &str = "Narsor login finished. You can close this window.";
const STALE_PAGE: &str =
    "This is not the Narsor login in progress. Start the login again from the terminal.";
const FAILED_PAGE: &str = "Narsor login failed. Return to the terminal for details.";

/// A bound loopback listener and the redirect URI that reaches it.
pub(super) struct Loopback {
    listeners: Vec<TcpListener>,
    /// The URI sent to the provider: the configured host, the bound port.
    pub(super) redirect_uri: String,
    path: String,
}

impl Loopback {
    /// Binds on the redirect URI's host (`localhost`: both `127.0.0.1` and
    /// `[::1]`) and port (absent or `0`: an ephemeral one).
    pub(super) async fn bind(redirect_uri: &str) -> Result<Loopback, LoginError> {
        let mut url = Url::parse(redirect_uri).map_err(|error| {
            LoginError::Config(format!(
                "the redirect URI '{redirect_uri}' is not a URL: {error}"
            ))
        })?;
        let port = url.port().unwrap_or(0);
        let host = url.host_str().unwrap_or_default().to_string();
        let first: SocketAddr = match host.as_str() {
            "127.0.0.1" | "localhost" => (Ipv4Addr::LOCALHOST, port).into(),
            "[::1]" => (Ipv6Addr::LOCALHOST, port).into(),
            _ => {
                return Err(LoginError::Config(format!(
                    "the redirect URI '{redirect_uri}' is not on 127.0.0.1, localhost or [::1]"
                )))
            }
        };
        let listener = TcpListener::bind(first).await.map_err(|error| {
            LoginError::Io(format!(
                "cannot listen on {first} for the login callback: {error}"
            ))
        })?;
        let bound = listener
            .local_addr()
            .map_err(|error| LoginError::Io(error.to_string()))?
            .port();
        let mut listeners = vec![listener];
        if host == "localhost" {
            // A browser may resolve localhost to ::1 first. A host without
            // IPv6 keeps the IPv4 listener only; but a port somebody else
            // holds on ::1 would hand them the callback, so that fails.
            match TcpListener::bind((Ipv6Addr::LOCALHOST, bound)).await {
                Ok(v6) => listeners.push(v6),
                Err(error) if error.kind() == std::io::ErrorKind::AddrNotAvailable => {}
                Err(error) => {
                    return Err(LoginError::Io(format!(
                        "cannot listen on [::1]:{bound} for the login callback ({error}); \
                         another program may hold the port: choose another port, or use \
                         127.0.0.1 in the redirect URI"
                    )))
                }
            }
        }
        url.set_port(Some(bound))
            .map_err(|()| LoginError::Config(format!("cannot set a port on '{redirect_uri}'")))?;
        Ok(Loopback {
            listeners,
            redirect_uri: url.to_string(),
            path: url.path().to_string(),
        })
    }

    /// Waits for the callback and returns its code. Requests to other paths
    /// get `404` and do not end the wait. The listeners close when the wait
    /// ends, and also when the wait is dropped first (a timeout, or a login
    /// job that was aborted).
    pub(super) async fn wait_for_code(self, expected_state: &str) -> Result<String, LoginError> {
        let (sender, mut outcomes) = mpsc::channel::<Result<String, LoginError>>(4);
        // Dropping the set aborts the accept loops, which own the listeners.
        let mut accepting = JoinSet::new();
        for listener in self.listeners {
            let sender = sender.clone();
            let path = self.path.clone();
            let state = expected_state.to_string();
            accepting.spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let sender = sender.clone();
                    let path = path.clone();
                    let state = state.clone();
                    tokio::spawn(async move {
                        if let Some(outcome) = serve(stream, &path, &state).await {
                            let _ = sender.send(outcome).await;
                        }
                    });
                }
            });
        }
        drop(sender);
        let outcome = outcomes.recv().await;
        drop(accepting);
        outcome.unwrap_or_else(|| Err(LoginError::Io("the login callback listener stopped".into())))
    }
}

/// Serves one connection: `None` when it was not the callback.
async fn serve(
    mut stream: TcpStream,
    path: &str,
    expected_state: &str,
) -> Option<Result<String, LoginError>> {
    let head = tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream))
        .await
        .ok()??;
    let target = head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or_default();
    let url = Url::parse(&format!("http://loopback{target}")).ok();
    let Some(url) = url.filter(|url| url.path() == path) else {
        respond(&mut stream, "404 Not Found", "Not found.").await;
        return None;
    };
    // A callback of another login (a stale tab, another local program)
    // must not end this one: it is refused, and the wait goes on.
    if state_of(&url).as_deref() != Some(expected_state) {
        respond(&mut stream, "400 Bad Request", STALE_PAGE).await;
        return None;
    }
    let outcome = callback_outcome(&url);
    let page = if outcome.is_ok() {
        DONE_PAGE
    } else {
        FAILED_PAGE
    };
    respond(&mut stream, "200 OK", page).await;
    Some(outcome)
}

fn state_of(url: &Url) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
}

/// The code of a callback that carries this login's state.
fn callback_outcome(url: &Url) -> Result<String, LoginError> {
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if let Some(error) = param("error") {
        let description = param("error_description")
            .map(|text| format!(": {}", printable(&text)))
            .unwrap_or_default();
        return Err(LoginError::Denied(format!(
            "{}{description}",
            printable(&error)
        )));
    }
    param("code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| LoginError::Denied("the login callback carried no code".to_string()))
}

/// The request head, at most [`MAX_HEAD`] bytes; `None` when it is longer
/// or the connection closed first.
async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::with_capacity(1024);
    let mut buffer = [0u8; 1024];
    loop {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        head.extend_from_slice(&buffer[..read]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8(head).ok();
        }
        if head.len() > MAX_HEAD {
            return None;
        }
    }
}

async fn respond(stream: &mut TcpStream, status: &str, text: &str) {
    let body = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Narsor</title></head>\
         <body><p>{text}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_aborted_wait_frees_the_callback_port() {
        let loopback = Loopback::bind("http://127.0.0.1:0/callback").await.unwrap();
        let port = Url::parse(&loopback.redirect_uri).unwrap().port().unwrap();
        let waiting = tokio::spawn(async move { loopback.wait_for_code("state").await });
        tokio::task::yield_now().await;

        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());

        // The accept loop ends at its next poll, not at once.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "port {port} is still held after the login was aborted"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
