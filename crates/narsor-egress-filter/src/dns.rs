//! Names: the resolver that answers the task's DNS queries, and the lookups
//! that the filter makes for itself.
//!
//! The task's queries arrive on `127.0.0.1:15053` (UDP and TCP). A query
//! for a name that the allowlist allows (or for a search expansion of one)
//! goes to the Pod's upstream resolver; its answer goes back to the task,
//! and the IPs in it become usable for plain TCP to that name. Other names
//! get NXDOMAIN. Only a query for an unlisted name itself is reported, not
//! its search expansions, and an AAAA query for a listed name gets an empty
//! answer, because IPv6 egress is always dropped.
//!
//! A query that ends in a search suffix can be an expansion or the name
//! itself (`postgres.db.svc.cluster.local` is both). The resolver keeps the
//! names that recent expansions were made of for [`EXPANSION_MEMORY`]. When
//! a query asks for one of them, it is the last try of the task's resolver
//! (search list first, as with `ndots:5`) and it is reported. A name that
//! the task's resolver asks before its expansions (at least `ndots` dots, or
//! a final dot) and that ends in a search suffix is not reported.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hickory_proto::op::{Message, MessageType, OpCode, Query, ResponseCode};
use hickory_proto::rr::{Name, RData, RecordType};
use narsor_model::domain::task_egress::EgressCheckKind;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use crate::filter::Filter;
use crate::policy::{Attempt, Decision};

/// The port that blocked DNS attempts are reported with.
pub const DNS_PORT: u16 = 53;
/// How long one exchange with the upstream resolver may take.
pub const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a TCP client of the resolver may stay silent.
pub const TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// The path of the Pod's resolver configuration.
pub const RESOLV_CONF: &str = "/etc/resolv.conf";
/// How long the resolver keeps the names that an expansion was made of.
pub const EXPANSION_MEMORY: Duration = Duration::from_secs(10);
/// The most names that the resolver keeps for [`EXPANSION_MEMORY`].
const MAX_EXPANDED_NAMES: usize = 1024;

/// The transport of one DNS exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Udp,
    Tcp,
}

/// An exchange with the upstream resolver in progress.
pub type Exchange = Pin<Box<dyn Future<Output = io::Result<Vec<u8>>> + Send>>;

/// The Pod's upstream resolver: sends one DNS message, returns the answer.
pub trait Upstream: Send + Sync {
    fn exchange(&self, query: Vec<u8>, transport: Transport) -> Exchange;
}

/// The parts of `/etc/resolv.conf` that the filter uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvConf {
    /// The first IPv4 `nameserver`.
    pub nameserver: Option<Ipv4Addr>,
    /// The `search` list (or the `domain`), without final dots.
    pub search: Vec<String>,
    /// `options ndots:`, 1 when not given.
    pub ndots: usize,
}

impl ResolvConf {
    pub fn parse(text: &str) -> Self {
        let mut conf = Self {
            nameserver: None,
            search: Vec::new(),
            ndots: 1,
        };
        let mut domain = None;
        for line in text.lines() {
            let mut words = line.split_whitespace();
            match words.next() {
                Some("nameserver") => {
                    if conf.nameserver.is_none() {
                        conf.nameserver = words.next().and_then(|word| word.parse().ok());
                    }
                }
                Some("search") => conf.search = words.map(normalise).collect(),
                Some("domain") => domain = words.next().map(normalise),
                Some("options") => {
                    for option in words {
                        if let Some(ndots) = option.strip_prefix("ndots:") {
                            conf.ndots = ndots.parse::<usize>().map_or(conf.ndots, |n| n.min(15));
                        }
                    }
                }
                _ => {}
            }
        }
        if conf.search.is_empty() {
            conf.search.extend(domain);
        }
        conf.search.retain(|suffix| !suffix.is_empty());
        conf
    }

    pub fn read(path: &str) -> io::Result<Self> {
        std::fs::read_to_string(path).map(|text| Self::parse(&text))
    }
}

/// Lower case, without a final dot.
fn normalise(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    name.strip_suffix('.').unwrap_or(&name).to_string()
}

/// The upstream resolver over the network.
#[derive(Debug, Clone)]
pub struct NetworkUpstream {
    server: SocketAddr,
}

impl NetworkUpstream {
    pub fn new(server: SocketAddr) -> Self {
        Self { server }
    }

    async fn over_udp(server: SocketAddr, query: Vec<u8>) -> io::Result<Vec<u8>> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        socket.connect(server).await?;
        socket.send(&query).await?;
        let mut buffer = vec![0; usize::from(u16::MAX)];
        loop {
            let length = socket.recv(&mut buffer).await?;
            // An answer carries the id of its query in its first two bytes.
            if length >= 2 && query.len() >= 2 && buffer[..2] == query[..2] {
                buffer.truncate(length);
                return Ok(buffer);
            }
        }
    }

    async fn over_tcp(server: SocketAddr, query: Vec<u8>) -> io::Result<Vec<u8>> {
        let mut stream = TcpStream::connect(server).await?;
        write_framed(&mut stream, &query).await?;
        read_framed(&mut stream).await
    }
}

impl Upstream for NetworkUpstream {
    fn exchange(&self, query: Vec<u8>, transport: Transport) -> Exchange {
        let server = self.server;
        Box::pin(async move {
            let exchange = async move {
                match transport {
                    Transport::Udp => Self::over_udp(server, query).await,
                    Transport::Tcp => Self::over_tcp(server, query).await,
                }
            };
            tokio::time::timeout(UPSTREAM_TIMEOUT, exchange)
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "the resolver did not answer")
                })?
        })
    }
}

async fn write_framed(stream: &mut (impl AsyncWriteExt + Unpin), message: &[u8]) -> io::Result<()> {
    let length = u16::try_from(message.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a DNS message over 64 KiB"))?;
    let mut framed = Vec::with_capacity(message.len() + 2);
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(message);
    stream.write_all(&framed).await
}

async fn read_framed(stream: &mut (impl AsyncReadExt + Unpin)) -> io::Result<Vec<u8>> {
    let length = stream.read_u16().await?;
    let mut message = vec![0; usize::from(length)];
    stream.read_exact(&mut message).await?;
    Ok(message)
}

/// The resolver that answers the task's queries.
pub struct Resolver {
    filter: Arc<Filter>,
    upstream: Arc<dyn Upstream>,
    search: Vec<String>,
    /// The names that recent expansions of unlisted names were made of,
    /// with the time of the expansion.
    expanded: Mutex<HashMap<String, Instant>>,
}

impl Resolver {
    pub fn new(filter: Arc<Filter>, upstream: Arc<dyn Upstream>, conf: &ResolvConf) -> Self {
        Self {
            filter,
            upstream,
            search: conf.search.clone(),
            expanded: Mutex::new(HashMap::new()),
        }
    }

    /// The answer to the task's DNS message `query`, or `None` when it
    /// gets no answer at all.
    pub async fn answer(&self, query: &[u8], transport: Transport) -> Option<Vec<u8>> {
        let Ok(request) = Message::from_vec(query) else {
            let id = u16::from_be_bytes([*query.first()?, *query.get(1)?]);
            return encode(Message::error_msg(id, OpCode::Query, ResponseCode::FormErr));
        };
        let [question] = request.queries.as_slice() else {
            return encode(reply(&request, ResponseCode::FormErr));
        };
        if request.metadata.message_type != MessageType::Query
            || request.metadata.op_code != OpCode::Query
        {
            return encode(reply(&request, ResponseCode::NotImp));
        }
        let name = normalise(&question.name.to_ascii());
        let listed = match self.classify(&name) {
            QueryName::Listed(listed) => listed,
            QueryName::Expansion { heads } => {
                if self.was_expanded(&name) {
                    self.filter.blocked(&name, DNS_PORT, EgressCheckKind::Dns);
                } else {
                    self.remember_expansion(heads);
                }
                return encode(reply(&request, ResponseCode::NXDomain));
            }
            QueryName::Unlisted => {
                self.filter.blocked(&name, DNS_PORT, EgressCheckKind::Dns);
                return encode(reply(&request, ResponseCode::NXDomain));
            }
        };
        if question.query_type == RecordType::AAAA {
            return encode(reply(&request, ResponseCode::NoError));
        }
        match self.upstream.exchange(query.to_vec(), transport).await {
            Ok(answer) => {
                self.remember(&listed, &answer);
                Some(answer)
            }
            Err(error) => {
                tracing::warn!(%error, "the upstream resolver did not answer a query of the task");
                encode(reply(&request, ResponseCode::ServFail))
            }
        }
    }

    /// Whether `name` is listed, a search expansion of a listed name (which
    /// then counts), or a search expansion of an unlisted one, with the
    /// names it may be an expansion of.
    fn classify(&self, name: &str) -> QueryName {
        let listed = |name: &str| {
            let attempt = Attempt::Dns {
                name: name.to_string(),
            };
            matches!(self.filter.decide(&attempt), Decision::Allow { .. })
        };
        if listed(name) {
            return QueryName::Listed(name.to_string());
        }
        let mut heads = Vec::new();
        for suffix in &self.search {
            let head = name
                .strip_suffix(suffix.as_str())
                .and_then(|head| head.strip_suffix('.'))
                .filter(|head| !head.is_empty());
            if let Some(head) = head {
                if listed(head) {
                    return QueryName::Listed(head.to_string());
                }
                heads.push(head.to_string());
            }
        }
        if heads.is_empty() {
            QueryName::Unlisted
        } else {
            QueryName::Expansion { heads }
        }
    }

    /// Whether a recent expansion was made of `name`.
    fn was_expanded(&self, name: &str) -> bool {
        let expanded = self
            .expanded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        expanded
            .get(name)
            .is_some_and(|at| at.elapsed() < EXPANSION_MEMORY)
    }

    /// Keeps `heads`, the names that an expansion may be made of, for
    /// [`EXPANSION_MEMORY`], within [`MAX_EXPANDED_NAMES`].
    fn remember_expansion(&self, heads: Vec<String>) {
        let mut expanded = self
            .expanded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        expanded.retain(|_, at| at.elapsed() < EXPANSION_MEMORY);
        let now = Instant::now();
        for head in heads {
            if expanded.len() >= MAX_EXPANDED_NAMES {
                break;
            }
            expanded.insert(head, now);
        }
    }

    /// Makes the IPv4 addresses of `answer` usable for plain TCP to the
    /// listed name `listed`.
    fn remember(&self, listed: &str, answer: &[u8]) {
        let Ok(answer) = Message::from_vec(answer) else {
            return;
        };
        for record in &answer.answers {
            if let RData::A(a) = &record.data {
                let ttl = Duration::from_secs(u64::from(record.ttl));
                self.filter.answered(listed, a.0, ttl);
            }
        }
    }

    /// Answers the queries that arrive on `socket`, for ever.
    pub async fn serve_udp(self: Arc<Self>, socket: UdpSocket) {
        let socket = Arc::new(socket);
        let mut buffer = vec![0; usize::from(u16::MAX)];
        loop {
            let (length, client) = match socket.recv_from(&mut buffer).await {
                Ok(received) => received,
                Err(error) => {
                    tracing::warn!(%error, "the DNS socket failed to receive");
                    continue;
                }
            };
            let query = buffer[..length].to_vec();
            let resolver = Arc::clone(&self);
            let socket = Arc::clone(&socket);
            tokio::spawn(async move {
                if let Some(answer) = resolver.answer(&query, Transport::Udp).await {
                    let _ = socket.send_to(&answer, client).await;
                }
            });
        }
    }

    /// Answers the queries of each TCP client of `listener`, for ever.
    pub async fn serve_tcp(self: Arc<Self>, listener: TcpListener) {
        loop {
            let mut stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::warn!(%error, "the DNS listener failed to accept");
                    continue;
                }
            };
            let resolver = Arc::clone(&self);
            tokio::spawn(async move {
                while let Ok(Ok(query)) =
                    tokio::time::timeout(TCP_IDLE_TIMEOUT, read_framed(&mut stream)).await
                {
                    let Some(answer) = resolver.answer(&query, Transport::Tcp).await else {
                        return;
                    };
                    if write_framed(&mut stream, &answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    }
}

enum QueryName {
    /// The listed name that the query is for, itself or by expansion.
    Listed(String),
    /// The names before each search suffix that the query ends in.
    Expansion {
        heads: Vec<String>,
    },
    Unlisted,
}

/// An answer to `request` with its question and `code`, and no records.
fn reply(request: &Message, code: ResponseCode) -> Message {
    let mut answer = Message::response(request.metadata.id, request.metadata.op_code);
    answer.metadata.recursion_desired = request.metadata.recursion_desired;
    answer.metadata.recursion_available = true;
    answer.metadata.response_code = code;
    answer.add_queries(request.queries.iter().cloned());
    answer
}

fn encode(message: Message) -> Option<Vec<u8>> {
    message.to_vec().ok()
}

/// The lookups that the filter makes for itself: the address of a name that
/// it allows, and of the Narsor server for its reports. A name is tried with
/// the search list and `ndots` of the Pod's resolver configuration, as the
/// Pod's own resolver does.
pub struct Lookup {
    upstream: Arc<dyn Upstream>,
    conf: ResolvConf,
}

impl Lookup {
    pub fn new(upstream: Arc<dyn Upstream>, conf: ResolvConf) -> Self {
        Self { upstream, conf }
    }

    /// The IPv4 addresses of `name`.
    pub async fn resolve(&self, name: &str) -> io::Result<Vec<Ipv4Addr>> {
        let mut failure = None;
        for candidate in self.candidates(name) {
            match self.query_a(&candidate).await {
                Ok(ips) if !ips.is_empty() => return Ok(ips),
                Ok(_) => {}
                Err(error) => failure = Some(error),
            }
        }
        Err(failure.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("'{name}' has no IPv4 address"),
            )
        }))
    }

    /// The names to try for `name`, in order: as written first when it has
    /// `ndots` dots or more, else the search expansions first. A name with
    /// a final dot is tried only as written.
    fn candidates(&self, name: &str) -> Vec<String> {
        if let Some(absolute) = name.strip_suffix('.') {
            return vec![absolute.to_string()];
        }
        let expansions = self
            .conf
            .search
            .iter()
            .map(|suffix| format!("{name}.{suffix}"));
        if name.matches('.').count() >= self.conf.ndots {
            std::iter::once(name.to_string())
                .chain(expansions)
                .collect()
        } else {
            expansions
                .chain(std::iter::once(name.to_string()))
                .collect()
        }
    }

    /// The A records of `name`: over UDP, and over TCP when the UDP answer
    /// is truncated. Empty when the name has none.
    async fn query_a(&self, name: &str) -> io::Result<Vec<Ipv4Addr>> {
        let name = Name::from_ascii(format!("{name}."))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        let mut message = Message::query();
        message.metadata.recursion_desired = true;
        message.add_query(Query::query(name, RecordType::A));
        let query = message
            .to_vec()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        let decode = |answer: Vec<u8>| {
            Message::from_vec(&answer)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
        };
        let mut answer = decode(
            self.upstream
                .exchange(query.clone(), Transport::Udp)
                .await?,
        )?;
        if answer.metadata.truncation {
            answer = decode(self.upstream.exchange(query, Transport::Tcp).await?)?;
        }
        if answer.metadata.id != message.metadata.id
            || answer.metadata.response_code != ResponseCode::NoError
        {
            return Ok(Vec::new());
        }
        Ok(answer
            .answers
            .iter()
            .filter_map(|record| match &record.data {
                RData::A(a) => Some(a.0),
                _ => None,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{filter_with, FakeUpstream, RecordingSender};
    use std::net::SocketAddrV4;

    const SEARCH: &str = "nameserver 10.96.0.10\nsearch ns.svc.cluster.local svc.cluster.local cluster.local\noptions ndots:5\n";

    fn query(name: &str, record_type: RecordType) -> Vec<u8> {
        let mut message = Message::query();
        message.add_query(Query::query(Name::from_ascii(name).unwrap(), record_type));
        message.to_vec().unwrap()
    }

    async fn ask(resolver: &Resolver, name: &str, record_type: RecordType) -> Message {
        let answer = resolver
            .answer(&query(name, record_type), Transport::Udp)
            .await
            .expect("an answer");
        Message::from_vec(&answer).unwrap()
    }

    fn ips(message: &Message) -> Vec<Ipv4Addr> {
        message
            .answers
            .iter()
            .filter_map(|record| match &record.data {
                RData::A(a) => Some(a.0),
                _ => None,
            })
            .collect()
    }

    fn tcp_allowed(filter: &Filter, ip: Ipv4Addr, port: u16) -> bool {
        let original = SocketAddrV4::new(ip, port);
        matches!(
            filter.decide(&Attempt::Tcp { original }),
            Decision::Allow { .. }
        )
    }

    #[tokio::test]
    async fn an_unlisted_name_gets_nxdomain_and_a_listed_one_is_forwarded() {
        let (filter, reporter) = filter_with(&["api.example-model.com"]);
        let ip = Ipv4Addr::new(198, 51, 100, 7);
        let upstream = FakeUpstream::answering(&[("api.example-model.com", ip)]);
        let resolver = Resolver::new(
            Arc::clone(&filter),
            upstream.clone(),
            &ResolvConf::parse(SEARCH),
        );

        let blocked = ask(&resolver, "other.example.com.", RecordType::A).await;
        let listed = ask(&resolver, "api.example-model.com.", RecordType::A).await;

        assert_eq!(blocked.metadata.response_code, ResponseCode::NXDomain);
        assert_eq!(listed.metadata.response_code, ResponseCode::NoError);
        assert_eq!(ips(&listed), [ip]);
        assert_eq!(upstream.asked(), ["api.example-model.com"]);
        assert!(tcp_allowed(&filter, ip, 443), "the answer IP is usable");
        let sender = RecordingSender::delivering();
        reporter.flush(&sender).await;
        let records = sender.records();
        assert_eq!(records.len(), 1);
        let reported: Vec<_> = records[0]
            .iter()
            .map(|record| (record.target.as_str(), record.port, record.kind))
            .collect();
        assert_eq!(reported, [("other.example.com", 53, EgressCheckKind::Dns)]);
    }

    #[tokio::test]
    async fn a_search_expansion_of_the_server_name_is_forwarded() {
        let (filter, reporter) = filter_with(&[]);
        let ip = Ipv4Addr::new(10, 96, 0, 20);
        let upstream = FakeUpstream::answering(&[("narsor-server.ns.svc.cluster.local", ip)]);
        let resolver = Resolver::new(
            Arc::clone(&filter),
            upstream.clone(),
            &ResolvConf::parse(SEARCH),
        );

        let answer = ask(
            &resolver,
            "narsor-server.ns.svc.cluster.local.",
            RecordType::A,
        )
        .await;

        assert_eq!(ips(&answer), [ip]);
        assert_eq!(upstream.asked(), ["narsor-server.ns.svc.cluster.local"]);
        assert!(
            tcp_allowed(&filter, ip, 8081),
            "the IP counts for the server name"
        );
        let sender = RecordingSender::delivering();
        reporter.flush(&sender).await;
        assert!(sender.records().is_empty());
    }

    /// A lookup of an unlisted name by a resolver with the Kubernetes search
    /// list and `ndots:5` reports the name once, also when it ends in a
    /// search suffix itself.
    #[tokio::test]
    async fn a_lookup_in_search_order_reports_only_the_name_itself() {
        for (name, tries) in [
            (
                "postgres.db.svc.cluster.local",
                [
                    "postgres.db.svc.cluster.local.ns.svc.cluster.local.",
                    "postgres.db.svc.cluster.local.svc.cluster.local.",
                    "postgres.db.svc.cluster.local.cluster.local.",
                    "postgres.db.svc.cluster.local.",
                ],
            ),
            (
                "postgres.db",
                [
                    "postgres.db.ns.svc.cluster.local.",
                    "postgres.db.svc.cluster.local.",
                    "postgres.db.cluster.local.",
                    "postgres.db.",
                ],
            ),
        ] {
            let (filter, reporter) = filter_with(&[]);
            let upstream = FakeUpstream::answering(&[]);
            let resolver = Resolver::new(filter, upstream, &ResolvConf::parse(SEARCH));

            for tried in tries {
                let answer = ask(&resolver, tried, RecordType::A).await;
                assert_eq!(answer.metadata.response_code, ResponseCode::NXDomain);
            }

            let sender = RecordingSender::delivering();
            reporter.flush(&sender).await;
            let reported: Vec<_> = sender
                .records()
                .concat()
                .into_iter()
                .map(|record| record.target)
                .collect();
            assert_eq!(reported, [name], "{name}");
        }
    }

    #[tokio::test]
    async fn expansions_of_unlisted_names_and_aaaa_of_listed_names_are_not_reported() {
        let (filter, reporter) = filter_with(&["api.example-model.com"]);
        let upstream =
            FakeUpstream::answering(&[("api.example-model.com", Ipv4Addr::new(198, 51, 100, 7))]);
        let resolver = Resolver::new(filter, upstream.clone(), &ResolvConf::parse(SEARCH));

        let expansion = ask(
            &resolver,
            "other.example.com.ns.svc.cluster.local.",
            RecordType::A,
        )
        .await;
        let aaaa = ask(&resolver, "api.example-model.com.", RecordType::AAAA).await;

        assert_eq!(expansion.metadata.response_code, ResponseCode::NXDomain);
        assert_eq!(aaaa.metadata.response_code, ResponseCode::NoError);
        assert!(aaaa.answers.is_empty());
        assert!(upstream.asked().is_empty());
        let sender = RecordingSender::delivering();
        reporter.flush(&sender).await;
        assert!(sender.records().is_empty());
    }
}
