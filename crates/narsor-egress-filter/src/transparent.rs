//! The transparent input: the task's TCP connections, redirected by the
//! nftables rules to `127.0.0.1:15001`.
//!
//! For each connection the filter takes the destination that the task sent
//! (`SO_ORIGINAL_DST`) and reads the first bytes for at most
//! [`PEEK_TIMEOUT`], then reads on until it can judge them, for at most
//! [`CLASSIFY_TIMEOUT`] and [`MAX_PEEK_BYTES`]:
//!
//! | First bytes | Attempt |
//! |---|---|
//! | a TLS ClientHello with a server name | TLS, with that name |
//! | a TLS handshake record (`0x16 0x03`) without a server name, malformed, or not whole at a limit | TLS without a name: only a CIDR entry allows it |
//! | an HTTP/1 request head with one `Host` and a path target | HTTP, with that host |
//! | an HTTP/1 request head with two `Host` headers, an absolute or `CONNECT` target, or not whole at a limit | HTTP without a name: only a CIDR entry allows it |
//! | anything else | plain TCP |
//! | nothing within [`PEEK_TIMEOUT`] (the server speaks first) | plain TCP, judged again later |
//!
//! An allowed connection goes to the address that the policy names (for a
//! name, one that the filter resolves itself), the bytes read so far first,
//! then both ways. A forwarded HTTP request head to a listed name carries
//! `Connection: close`, so the server takes no second request that the
//! filter did not read. A blocked connection is closed and reported.
//!
//! A silent client is judged as plain TCP; when allowed, the filter
//! connects and passes the server's bytes to the task, and judges the
//! task's first bytes when they come. A TLS or HTTP attempt must then be
//! allowed itself, or the connection is closed and reported; other bytes
//! stay plain TCP.
//!
//! A connection that passes no bytes either way for [`IDLE_TIMEOUT`] is
//! closed, and the filter handles at most [`MAX_CONNECTIONS`] at once.

use std::future::Future;
use std::io;
use std::net::SocketAddrV4;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use narsor_model::domain::task_egress::EgressCheckKind;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::dns::Lookup;
use crate::filter::Filter;
use crate::http_host::RequestHead;
use crate::policy::{Attempt, Decision, Target};

/// How long the filter waits for the first bytes of the task before it
/// judges the connection as plain TCP.
pub const PEEK_TIMEOUT: Duration = Duration::from_millis(500);
/// How long the filter reads a started ClientHello or request head.
pub const CLASSIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// The most bytes that the filter reads before it judges a connection.
pub const MAX_PEEK_BYTES: usize = 16 * 1024;
/// How long a connect to an allowed destination may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a connection may pass no bytes in either direction.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The most connections that the filter handles at once; it closes each
/// further one at once.
pub const MAX_CONNECTIONS: usize = 512;

/// A byte stream in both directions.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A connect in progress.
pub type Connecting = Pin<Box<dyn Future<Output = io::Result<Box<dyn Stream>>> + Send>>;

/// Opens the filter's own connection to an allowed destination.
pub trait Connector: Send + Sync {
    fn connect(&self, to: SocketAddrV4) -> Connecting;
}

/// Connects over the network.
#[derive(Debug, Clone, Copy, Default)]
pub struct TcpConnector;

impl Connector for TcpConnector {
    fn connect(&self, to: SocketAddrV4) -> Connecting {
        Box::pin(async move {
            let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(to))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the connect timed out"))??;
            Ok(Box::new(stream) as Box<dyn Stream>)
        })
    }
}

/// The transparent input of the filter.
pub struct Transparent {
    filter: Arc<Filter>,
    lookup: Arc<Lookup>,
    connector: Arc<dyn Connector>,
}

impl Transparent {
    pub fn new(filter: Arc<Filter>, lookup: Arc<Lookup>, connector: Arc<dyn Connector>) -> Self {
        Self {
            filter,
            lookup,
            connector,
        }
    }

    /// Judges the task's connection `client` to `original` and carries out
    /// the decision.
    pub async fn handle(&self, mut client: impl Stream, original: SocketAddrV4) {
        let mut bytes = Vec::new();
        let silent = !matches!(
            tokio::time::timeout(PEEK_TIMEOUT, read_more(&mut client, &mut bytes)).await,
            Ok(Ok(_))
        );
        let attempt = if silent {
            Attempt::Tcp { original }
        } else {
            classify(&mut client, &mut bytes, original).await
        };
        let Some((address, first_bytes)) = self.judge(&attempt, bytes).await else {
            return;
        };
        let upstream = match self.connector.connect(address).await {
            Ok(upstream) => upstream,
            Err(error) => {
                tracing::debug!(%address, %error, "an allowed destination cannot be reached");
                return;
            }
        };
        let first_bytes = if silent { None } else { Some(first_bytes) };
        let _ = self.relay(client, upstream, first_bytes, original).await;
    }

    /// Carries out the decision on `attempt`: reports a block, or gives the
    /// address to connect to and the bytes to send there first.
    async fn judge(&self, attempt: &Attempt, bytes: Vec<u8>) -> Option<(SocketAddrV4, Vec<u8>)> {
        let target = self.allowed(attempt)?;
        let bytes = forwarded(attempt, &target, bytes);
        let address = match target {
            Target::Address(address) => address,
            Target::Name { host, port } => match self.lookup.resolve(&host).await {
                Ok(ips) if !ips.is_empty() => SocketAddrV4::new(ips[0], port),
                Ok(_) => return None,
                Err(error) => {
                    tracing::warn!(%host, %error, "an allowed name cannot be resolved");
                    return None;
                }
            },
            Target::Query { .. } => return None,
        };
        Some((address, bytes))
    }

    /// The target of `attempt` when the policy allows it; reports it when
    /// the policy blocks it.
    fn allowed(&self, attempt: &Attempt) -> Option<Target> {
        match self.filter.decide(attempt) {
            Decision::Allow { target } => Some(target),
            Decision::Block { kind } => {
                let (target, port) = reported(attempt);
                self.filter.blocked(&target, port, kind);
                None
            }
        }
    }

    /// Copies `client` and `upstream` both ways until both ends close, an
    /// error, or [`IDLE_TIMEOUT`] without bytes. `first_bytes` go upstream
    /// first; `None` when the client was silent: its first bytes are then
    /// judged when they come, while the server's bytes already pass.
    async fn relay(
        &self,
        client: impl Stream,
        upstream: Box<dyn Stream>,
        first_bytes: Option<Vec<u8>>,
        original: SocketAddrV4,
    ) -> io::Result<()> {
        let activity = Activity::new();
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let (mut upstream_reader, mut upstream_writer) = tokio::io::split(upstream);
        let client_to_upstream = async {
            let first_bytes = match first_bytes {
                Some(bytes) => bytes,
                None => self.judge_late(&mut client_reader, original).await?,
            };
            upstream_writer.write_all(&first_bytes).await?;
            copy(&mut client_reader, &mut upstream_writer, &activity).await
        };
        let upstream_to_client = copy(&mut upstream_reader, &mut client_writer, &activity);
        tokio::select! {
            result = async { tokio::try_join!(client_to_upstream, upstream_to_client) } => {
                result.map(|_| ())
            }
            () = activity.idle() => Ok(()),
        }
    }

    /// Reads the first bytes of a client that was silent at first and
    /// judges them; an error when the policy blocks them.
    async fn judge_late(
        &self,
        client: &mut (impl AsyncRead + Unpin),
        original: SocketAddrV4,
    ) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if read_more(client, &mut bytes).await? == 0 {
            return Ok(bytes);
        }
        let attempt = classify(client, &mut bytes, original).await;
        if matches!(attempt, Attempt::Tcp { .. }) {
            return Ok(bytes);
        }
        match self.allowed(&attempt) {
            Some(target) => Ok(forwarded(&attempt, &target, bytes)),
            None => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the filter blocked the first bytes of the client",
            )),
        }
    }

    /// Accepts the redirected connections of `listener`, for ever.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::warn!(%error, "the TCP listener failed to accept");
                    continue;
                }
            };
            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                tracing::debug!("the filter handles the most connections; it closes a new one");
                continue;
            };
            let original = match original_destination(&stream) {
                Ok(original) => original,
                Err(error) => {
                    tracing::warn!(%error, "the original destination of a connection is unknown");
                    continue;
                }
            };
            let transparent = Arc::clone(&self);
            tokio::spawn(async move {
                transparent.handle(stream, original).await;
                drop(permit);
            });
        }
    }
}

/// When a connection last passed bytes.
struct Activity(Mutex<Instant>);

impl Activity {
    fn new() -> Self {
        Self(Mutex::new(Instant::now()))
    }

    fn touch(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// Ends when no bytes passed for [`IDLE_TIMEOUT`].
    async fn idle(&self) {
        loop {
            let deadline = *self.0.lock().unwrap_or_else(PoisonError::into_inner) + IDLE_TIMEOUT;
            if Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// Copies `from` to `to` until `from` ends, then shuts `to` down.
async fn copy(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    activity: &Activity,
) -> io::Result<()> {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let read = from.read(&mut buffer).await?;
        if read == 0 {
            return to.shutdown().await;
        }
        activity.touch();
        to.write_all(&buffer[..read]).await?;
    }
}

/// Reads on from `client` after the first `bytes` until they show an
/// attempt, for at most [`CLASSIFY_TIMEOUT`] and [`MAX_PEEK_BYTES`].
/// `bytes` keeps what was read, which the filter sends on first.
async fn classify(
    client: &mut (impl AsyncRead + Unpin),
    bytes: &mut Vec<u8>,
    original: SocketAddrV4,
) -> Attempt {
    let deadline = Instant::now() + CLASSIFY_TIMEOUT;
    loop {
        if let Some(attempt) = attempt_of(bytes, original) {
            return attempt;
        }
        if bytes.len() >= MAX_PEEK_BYTES {
            return unfinished(bytes, original);
        }
        match tokio::time::timeout_at(deadline, read_more(client, bytes)).await {
            Ok(Ok(read)) if read > 0 => {}
            _ => return unfinished(bytes, original),
        }
    }
}

/// Reads what `client` has, up to [`MAX_PEEK_BYTES`] in all.
async fn read_more(
    client: &mut (impl AsyncRead + Unpin),
    bytes: &mut Vec<u8>,
) -> io::Result<usize> {
    let mut chunk = vec![0; MAX_PEEK_BYTES - bytes.len()];
    let read = client.read(&mut chunk).await?;
    bytes.extend_from_slice(&chunk[..read]);
    Ok(read)
}

const TLS_HANDSHAKE_RECORD: u8 = 0x16;
const TLS_MAJOR_VERSION: u8 = 0x03;

/// The attempt that `bytes` show, or `None` when more bytes are needed.
fn attempt_of(bytes: &[u8], original: SocketAddrV4) -> Option<Attempt> {
    let port = original.port();
    if bytes.starts_with(&[TLS_HANDSHAKE_RECORD, TLS_MAJOR_VERSION]) {
        return Some(match crate::tls_sni::server_name(bytes).ok()? {
            Some(sni) => Attempt::Tls {
                sni,
                port,
                original: Some(original),
            },
            None => Attempt::Unnamed {
                kind: EgressCheckKind::Tls,
                original,
            },
        });
    }
    if bytes == [TLS_HANDSHAKE_RECORD] {
        return None;
    }
    Some(match crate::http_host::request_head(bytes).ok()? {
        RequestHead::Host(host) => Attempt::Http {
            host,
            port,
            original: Some(original),
        },
        RequestHead::Refused => Attempt::Unnamed {
            kind: EgressCheckKind::Http,
            original,
        },
        RequestHead::NotHttp | RequestHead::WithoutHost => Attempt::Tcp { original },
    })
}

/// The attempt of `bytes` that did not show one within the limits: a
/// started ClientHello or request head gives no name, never plain TCP.
fn unfinished(bytes: &[u8], original: SocketAddrV4) -> Attempt {
    if bytes.first() == Some(&TLS_HANDSHAKE_RECORD) {
        Attempt::Unnamed {
            kind: EgressCheckKind::Tls,
            original,
        }
    } else if crate::http_host::may_be_request(bytes) {
        Attempt::Unnamed {
            kind: EgressCheckKind::Http,
            original,
        }
    } else {
        Attempt::Tcp { original }
    }
}

/// The bytes that the filter sends first for the allowed `attempt` to
/// `target`: an HTTP request head to a listed name asks the server to
/// close after its response.
fn forwarded(attempt: &Attempt, target: &Target, bytes: Vec<u8>) -> Vec<u8> {
    match (attempt, target) {
        (Attempt::Http { .. }, Target::Name { .. }) => {
            crate::http_host::with_connection_close(&bytes)
        }
        _ => bytes,
    }
}

/// The target and port that a blocked `attempt` is reported with.
fn reported(attempt: &Attempt) -> (String, u16) {
    match attempt {
        Attempt::Dns { name } => (name.clone(), crate::dns::DNS_PORT),
        Attempt::Tls {
            sni: name, port, ..
        }
        | Attempt::Http {
            host: name, port, ..
        } => (name.clone(), *port),
        Attempt::Unnamed { original, .. } | Attempt::Tcp { original } => {
            (original.ip().to_string(), original.port())
        }
    }
}

/// The destination that the task sent, before the nftables rules
/// redirected the connection to the filter (`SO_ORIGINAL_DST`).
#[cfg(target_os = "linux")]
pub fn original_destination(stream: &TcpStream) -> io::Result<SocketAddrV4> {
    use std::os::fd::AsRawFd;

    let mut address: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `address` and `length` are valid for writes of a
    // `sockaddr_in`, and the descriptor belongs to `stream`.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_IP,
            libc::SO_ORIGINAL_DST,
            std::ptr::addr_of_mut!(address).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(SocketAddrV4::new(
        std::net::Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)),
        u16::from_be(address.sin_port),
    ))
}

/// The original destination exists only on Linux.
#[cfg(not(target_os = "linux"))]
pub fn original_destination(_stream: &TcpStream) -> io::Result<SocketAddrV4> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the original destination of a connection is known only on Linux",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::ResolvConf;
    use crate::test_support::{
        filter_with, FakeUpstream, RecordingSender, CLIENT_HELLO, CLIENT_HELLO_WITHOUT_SNI,
    };
    use narsor_model::domain::task_egress::EgressCheckKind;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;
    use tokio::io::DuplexStream;
    use tokio::sync::Notify;

    const PATIENCE: Duration = Duration::from_secs(30);

    /// Records each connect and hands the test the far end of the stream.
    #[derive(Default)]
    struct RecordingConnector {
        connections: Mutex<Vec<(SocketAddrV4, DuplexStream)>>,
        arrived: Notify,
    }

    impl RecordingConnector {
        async fn next(&self) -> (SocketAddrV4, DuplexStream) {
            tokio::time::timeout(PATIENCE, async {
                loop {
                    if let Some(connection) = self.connections.lock().unwrap().pop() {
                        return connection;
                    }
                    self.arrived.notified().await;
                }
            })
            .await
            .expect("a connect")
        }
    }

    impl Connector for RecordingConnector {
        fn connect(&self, to: SocketAddrV4) -> Connecting {
            let (near, far) = tokio::io::duplex(MAX_PEEK_BYTES * 2);
            self.connections.lock().unwrap().push((to, far));
            self.arrived.notify_one();
            Box::pin(async move { Ok(Box::new(near) as Box<dyn Stream>) })
        }
    }

    struct Setup {
        connector: Arc<RecordingConnector>,
        task: DuplexStream,
    }

    /// Starts handling one connection of the task to `original`.
    fn connect(
        filter: Arc<Filter>,
        upstream: Arc<FakeUpstream>,
        resolv_conf: &str,
        original: &str,
    ) -> Setup {
        let connector = Arc::new(RecordingConnector::default());
        let lookup = Arc::new(Lookup::new(upstream, ResolvConf::parse(resolv_conf)));
        let transparent = Transparent::new(filter, lookup, Arc::clone(&connector) as _);
        let (task, filter_side) = tokio::io::duplex(MAX_PEEK_BYTES * 2);
        let original = original.parse().unwrap();
        tokio::spawn(async move { transparent.handle(filter_side, original).await });
        Setup { connector, task }
    }

    async fn read_exactly(stream: &mut DuplexStream, length: usize) -> Vec<u8> {
        let mut bytes = vec![0; length];
        tokio::time::timeout(PATIENCE, stream.read_exact(&mut bytes))
            .await
            .expect("the bytes arrive")
            .unwrap();
        bytes
    }

    #[tokio::test]
    async fn an_allowed_tls_connection_is_sent_to_the_resolved_address() {
        let (filter, _) = filter_with(&["api.example-model.com"]);
        let resolved = Ipv4Addr::new(198, 51, 100, 7);
        let upstream = FakeUpstream::answering(&[("api.example-model.com", resolved)]);
        let mut setup = connect(
            filter,
            upstream,
            "nameserver 10.96.0.10\n",
            "203.0.113.9:443",
        );

        setup.task.write_all(CLIENT_HELLO).await.unwrap();
        let (target, mut server) = setup.connector.next().await;

        assert_eq!(target, SocketAddrV4::new(resolved, 443));
        assert_eq!(
            read_exactly(&mut server, CLIENT_HELLO.len()).await,
            CLIENT_HELLO
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_client_is_judged_as_plain_tcp_after_the_peek_timeout() {
        let (filter, _) = filter_with(&["git.internal.example:22"]);
        let ip = Ipv4Addr::new(10, 1, 1, 1);
        filter.answered("git.internal.example", ip, Duration::from_secs(60));
        let upstream = FakeUpstream::answering(&[]);
        let mut setup = connect(filter, upstream, "nameserver 10.96.0.10\n", "10.1.1.1:22");

        let (target, mut server) = setup.connector.next().await;
        server.write_all(b"SSH-2.0-server\r\n").await.unwrap();

        assert_eq!(target, SocketAddrV4::new(ip, 22));
        assert_eq!(
            read_exactly(&mut setup.task, 16).await,
            b"SSH-2.0-server\r\n"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_late_first_bytes_of_a_silent_client_reach_the_server_when_allowed() {
        let cases: [(&str, &str, &[u8], &[u8]); 3] = [
            (
                "plain TCP",
                "git.internal.example:22",
                b"SSH-2.0-client\r\n",
                b"SSH-2.0-client\r\n",
            ),
            (
                "TLS with a listed server name",
                "api.example-model.com:443",
                CLIENT_HELLO,
                CLIENT_HELLO,
            ),
            (
                "HTTP with a listed host",
                "api.example-model.com:80",
                b"GET / HTTP/1.1\r\nHost: api.example-model.com\r\n\r\n",
                b"GET / HTTP/1.1\r\nHost: api.example-model.com\r\nConnection: close\r\n\r\n",
            ),
        ];

        for (case, entry, late, expected) in cases {
            let (filter, _) = filter_with(&[entry]);
            let ip = Ipv4Addr::new(10, 1, 1, 1);
            let (host, port) = entry.split_once(':').unwrap();
            filter.answered(host, ip, Duration::from_secs(60));
            let upstream = FakeUpstream::answering(&[]);
            let original = format!("{ip}:{port}");
            let mut setup = connect(filter, upstream, "nameserver 10.96.0.10\n", &original);
            let (_, mut server) = setup.connector.next().await;
            server.write_all(b"banner\r\n").await.unwrap();
            assert_eq!(
                read_exactly(&mut setup.task, 8).await,
                b"banner\r\n",
                "{case}"
            );

            setup.task.write_all(late).await.unwrap();

            assert_eq!(
                read_exactly(&mut server, expected.len()).await,
                expected,
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn the_filter_resolves_a_partly_qualified_name_with_the_search_list() {
        let (filter, _) = filter_with(&[]);
        let server_ip = Ipv4Addr::new(10, 96, 0, 20);
        let upstream =
            FakeUpstream::answering(&[("narsor-server.ns.svc.cluster.local", server_ip)]);
        let resolv_conf = "nameserver 10.96.0.10\nsearch ns.svc.cluster.local svc.cluster.local cluster.local\noptions ndots:5\n";
        let mut setup = connect(filter, upstream, resolv_conf, "10.96.0.99:8081");
        let request = b"GET /v1 HTTP/1.1\r\nHost: narsor-server.ns.svc:8081\r\n\r\n";

        setup.task.write_all(request).await.unwrap();
        let (target, mut server) = setup.connector.next().await;

        let forwarded = crate::http_host::with_connection_close(request);
        assert_eq!(target, SocketAddrV4::new(server_ip, 8081));
        assert_eq!(read_exactly(&mut server, forwarded.len()).await, forwarded);
    }

    /// A TLS record header and the start of a ClientHello that claim more
    /// bytes than the filter reads, padded beyond [`MAX_PEEK_BYTES`].
    fn oversized_client_hello() -> Vec<u8> {
        let mut bytes = vec![0x16, 0x03, 0x01, 0xff, 0xff, 0x01, 0x00, 0xff, 0xfb];
        bytes.resize(MAX_PEEK_BYTES + 100, 0);
        bytes
    }

    #[tokio::test(start_paused = true)]
    async fn tls_without_a_listed_server_name_is_blocked_on_a_listed_hosts_ip() {
        let oversized = oversized_client_hello();
        let cases: [(&str, bool, &[u8], &str); 3] = [
            ("no SNI", false, CLIENT_HELLO_WITHOUT_SNI, "10.1.1.1"),
            ("larger than the peek limit", false, &oversized, "10.1.1.1"),
            (
                "unlisted SNI after the peek timeout",
                true,
                CLIENT_HELLO,
                "api.example-model.com",
            ),
        ];

        for (case, silent_first, hello, reported_target) in cases {
            let (filter, reporter) = filter_with(&["git.internal.example:443"]);
            filter.answered(
                "git.internal.example",
                Ipv4Addr::new(10, 1, 1, 1),
                Duration::from_secs(60),
            );
            let upstream = FakeUpstream::answering(&[]);
            let mut setup = connect(filter, upstream, "nameserver 10.96.0.10\n", "10.1.1.1:443");
            let mut server = if silent_first {
                Some(setup.connector.next().await.1)
            } else {
                None
            };

            let _ = setup.task.write_all(hello).await;
            let mut rest = Vec::new();
            let closed = tokio::time::timeout(PATIENCE, setup.task.read_to_end(&mut rest)).await;

            assert!(closed.is_ok(), "{case}: the connection is closed");
            if let Some(server) = server.as_mut() {
                let mut forwarded = Vec::new();
                let _ = server.read_to_end(&mut forwarded).await;
                assert!(forwarded.is_empty(), "{case}: nothing reaches the server");
            } else {
                assert!(
                    setup.connector.connections.lock().unwrap().is_empty(),
                    "{case}: no connect"
                );
            }
            let sender = RecordingSender::delivering();
            reporter.flush(&sender).await;
            let records = sender.records().concat();
            assert_eq!(records.len(), 1, "{case}");
            assert_eq!(
                (records[0].target.as_str(), records[0].port, records[0].kind),
                (reported_target, 443, EgressCheckKind::Tls),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn a_forwarded_http_request_head_asks_the_server_to_close() {
        let (filter, _) = filter_with(&["api.example-model.com:80"]);
        let resolved = Ipv4Addr::new(198, 51, 100, 7);
        let upstream = FakeUpstream::answering(&[("api.example-model.com", resolved)]);
        let mut setup = connect(
            filter,
            upstream,
            "nameserver 10.96.0.10\n",
            "203.0.113.9:80",
        );
        let request = b"GET / HTTP/1.1\r\nHost: api.example-model.com\r\nConnection: keep-alive\r\nKeep-Alive: timeout=5\r\nAccept: */*\r\n\r\n";
        let expected = b"GET / HTTP/1.1\r\nHost: api.example-model.com\r\nAccept: */*\r\nConnection: close\r\n\r\n";

        setup.task.write_all(request).await.unwrap();
        let (_, mut server) = setup.connector.next().await;

        assert_eq!(read_exactly(&mut server, expected.len()).await, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_without_bytes_for_the_idle_timeout_is_closed() {
        let (filter, _) = filter_with(&["git.internal.example:22"]);
        filter.answered(
            "git.internal.example",
            Ipv4Addr::new(10, 1, 1, 1),
            Duration::from_secs(60),
        );
        let upstream = FakeUpstream::answering(&[]);
        let mut setup = connect(filter, upstream, "nameserver 10.96.0.10\n", "10.1.1.1:22");
        let (_, _server) = setup.connector.next().await;
        let start = tokio::time::Instant::now();

        let mut rest = Vec::new();
        let closed =
            tokio::time::timeout(IDLE_TIMEOUT * 2, setup.task.read_to_end(&mut rest)).await;

        assert!(closed.is_ok(), "the filter closes the idle connection");
        assert!(start.elapsed() >= IDLE_TIMEOUT - PEEK_TIMEOUT);
    }
}
