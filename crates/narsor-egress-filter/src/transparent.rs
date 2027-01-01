//! The transparent input: the task's TCP connections, redirected by the
//! nftables rules to `127.0.0.1:15001`.
//!
//! For each connection the filter takes the destination that the task sent
//! (`SO_ORIGINAL_DST`) and reads the first bytes for at most
//! [`PEEK_TIMEOUT`]. A TLS ClientHello gives a TLS attempt with its server
//! name, an HTTP/1 request line gives an HTTP attempt with its `Host`, and
//! anything else, or silence (the server speaks first), gives a plain TCP
//! attempt. An allowed connection goes to the address that the policy names
//! (for a name, one that the filter resolves itself), the bytes read so far
//! first, then both ways unchanged. A blocked one is closed and reported.

use std::future::Future;
use std::io;
use std::net::SocketAddrV4;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::dns::Lookup;
use crate::filter::Filter;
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
        let (first_bytes, attempt) = classify(&mut client, original).await;
        let address = match self.filter.decide(&attempt) {
            Decision::Block { kind } => {
                let (target, port) = reported(&attempt);
                self.filter.blocked(&target, port, kind);
                return;
            }
            Decision::Allow {
                target: Target::Address(address),
            } => address,
            Decision::Allow {
                target: Target::Name { host, port },
            } => match self.lookup.resolve(&host).await {
                Ok(ips) if !ips.is_empty() => SocketAddrV4::new(ips[0], port),
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(%host, %error, "an allowed name cannot be resolved");
                    return;
                }
            },
            Decision::Allow {
                target: Target::Query { .. },
            } => return,
        };
        let mut upstream = match self.connector.connect(address).await {
            Ok(upstream) => upstream,
            Err(error) => {
                tracing::debug!(%address, %error, "an allowed destination cannot be reached");
                return;
            }
        };
        if upstream.write_all(&first_bytes).await.is_err() {
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    }

    /// Accepts the redirected connections of `listener`, for ever.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::warn!(%error, "the TCP listener failed to accept");
                    continue;
                }
            };
            let original = match original_destination(&stream) {
                Ok(original) => original,
                Err(error) => {
                    tracing::warn!(%error, "the original destination of a connection is unknown");
                    continue;
                }
            };
            let transparent = Arc::clone(&self);
            tokio::spawn(async move { transparent.handle(stream, original).await });
        }
    }
}

/// Reads the first bytes of `client` and builds the attempt they show.
/// Returns the bytes read, which the filter sends on first.
async fn classify(client: &mut impl Stream, original: SocketAddrV4) -> (Vec<u8>, Attempt) {
    let mut bytes = Vec::new();
    let plain = Attempt::Tcp { original };
    match tokio::time::timeout(PEEK_TIMEOUT, read_more(client, &mut bytes)).await {
        Ok(Ok(read)) if read > 0 => {}
        _ => return (bytes, plain),
    }
    let deadline = tokio::time::Instant::now() + CLASSIFY_TIMEOUT;
    loop {
        if let Some(attempt) = attempt_of(&bytes, original) {
            return (bytes, attempt);
        }
        if bytes.len() >= MAX_PEEK_BYTES {
            return (bytes, plain);
        }
        match tokio::time::timeout_at(deadline, read_more(client, &mut bytes)).await {
            Ok(Ok(read)) if read > 0 => {}
            _ => return (bytes, plain),
        }
    }
}

/// Reads what `client` has, up to [`MAX_PEEK_BYTES`] in all.
async fn read_more(client: &mut impl Stream, bytes: &mut Vec<u8>) -> io::Result<usize> {
    let mut chunk = vec![0; MAX_PEEK_BYTES - bytes.len()];
    let read = client.read(&mut chunk).await?;
    bytes.extend_from_slice(&chunk[..read]);
    Ok(read)
}

/// The attempt that `bytes` show, or `None` when more bytes are needed.
fn attempt_of(bytes: &[u8], original: SocketAddrV4) -> Option<Attempt> {
    let port = original.port();
    let original_known = Some(original);
    let plain = Attempt::Tcp { original };
    if bytes.first() == Some(&0x16) {
        return Some(match crate::tls_sni::server_name(bytes).ok()? {
            Some(sni) => Attempt::Tls {
                sni,
                port,
                original: original_known,
            },
            None => plain,
        });
    }
    Some(match crate::http_host::host(bytes).ok()? {
        Some(host) => Attempt::Http {
            host,
            port,
            original: original_known,
        },
        None => plain,
    })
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
        Attempt::Tcp { original } => (original.ip().to_string(), original.port()),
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
    use crate::test_support::{filter_with, FakeUpstream, CLIENT_HELLO};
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

        assert_eq!(target, SocketAddrV4::new(server_ip, 8081));
        assert_eq!(read_exactly(&mut server, request.len()).await, request);
    }
}
