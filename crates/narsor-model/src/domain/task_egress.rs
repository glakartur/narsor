//! The task egress allowlist: the entry type with its parsing, validation
//! and matching, the file that the controller gives the egress filter, and
//! the blocked-attempt records that the filter reports to the server.
//!
//! Set files, the owner API, the CLI and the filter all use these types, so
//! an entry has one format and one meaning everywhere.

use std::collections::BTreeSet;
use std::fmt;
use std::net::Ipv4Addr;

use chrono::{DateTime, Utc};
use narsor_protocol::controller::EgressEntryForm;
use narsor_protocol::identifier::TaskId;
use serde::{Deserialize, Serialize};

/// The UID of the `egress-filter` container. The nftables rules exempt it,
/// so the task UID must differ from it (the Kubernetes backend
/// configuration refuses it as the task UID).
pub const EGRESS_FILTER_UID: u32 = narsor_shared::kubernetes_backend::EGRESS_FILTER_UID;
/// The port on which the filter accepts the redirected TCP connections.
pub const EGRESS_FILTER_TCP_PORT: u16 = 15001;
/// The port on which the filter's resolver answers the redirected DNS queries.
pub const EGRESS_FILTER_DNS_PORT: u16 = 15053;
/// The ConfigMap, one per instance namespace, that holds the allowlist file.
pub const ALLOWLIST_CONFIG_MAP: &str = "narsor-task-egress-allowlist";
/// The key of [`ALLOWLIST_CONFIG_MAP`] that holds [`TaskEgressAllowlistFile`].
pub const ALLOWLIST_FILE_KEY: &str = "allowlist.json";
/// Env of the filter container: the path of the allowlist file.
pub const ALLOWLIST_FILE_ENV: &str = "NARSOR_EGRESS_ALLOWLIST_FILE";
/// Env of the filter container: the path of the reporter credential.
pub const REPORTER_CREDENTIAL_FILE_ENV: &str = "NARSOR_EGRESS_REPORTER_CREDENTIAL_FILE";
/// Env of the filter container: the server base URL for the reports.
pub const CONTROL_PLANE_URL_ENV: &str = "NARSOR_CONTROL_PLANE_URL";
/// Env of the filter container: the task of the Pod.
pub const TASK_ID_ENV: &str = "NARSOR_TASK_ID";
/// Where the filter container finds the allowlist file by default.
pub const DEFAULT_ALLOWLIST_FILE: &str = "/etc/narsor/egress/allowlist.json";
/// Where the filter container finds the reporter credential by default.
pub const DEFAULT_REPORTER_CREDENTIAL_FILE: &str = "/var/run/narsor/egress-reporter/credential";

/// The only port that a host entry without ports allows.
pub const DEFAULT_HOST_PORT: u16 = 443;
/// The most ports that one entry can list.
pub const MAX_ENTRY_PORTS: usize = 16;
/// The shortest CIDR prefix that an entry may have: a wider network opens
/// too much of the Internet to be a deliberate allowlist entry.
pub const MIN_CIDR_PREFIX: u32 = 8;
/// The longest host name, and the longest target of a blocked attempt.
pub const MAX_TARGET_LEN: usize = 253;
/// The highest count of one blocked-attempt record.
pub const MAX_ATTEMPT_COUNT: u32 = 10_000;
/// The most records in one report of the filter.
pub const MAX_REPORT_RECORDS: usize = 100;
/// The marker that starts a target written in the safe form.
pub const SAFE_TARGET_MARKER: char = '~';

/// One allowlist entry: a host with optional ports, or an IPv4 CIDR with
/// required ports.
///
/// Reading an entry only checks its shape and normalises the host (lower
/// case, an IDN as punycode). [`EgressEntry::problems`] tells whether the
/// entry is usable; an [`Allowlist`] ignores entries that are not.
///
/// Its wire form is [`EgressEntryForm`], one object with `host` or `cidr`,
/// shared with the owner API of `narsor-protocol`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EgressEntryForm", into = "EgressEntryForm")]
pub enum EgressEntry {
    /// `host` is a name, or `*.` and a name for exactly one extra label.
    /// No `ports` means [`DEFAULT_HOST_PORT`] only.
    Host {
        host: String,
        ports: Option<Vec<u32>>,
    },
    /// `cidr` is an IPv4 network such as `10.2.0.0/16`; `ports` is required.
    Cidr {
        cidr: String,
        ports: Option<Vec<u32>>,
    },
}

impl TryFrom<EgressEntryForm> for EgressEntry {
    type Error = String;

    fn try_from(form: EgressEntryForm) -> Result<Self, Self::Error> {
        match (form.host, form.cidr) {
            (Some(host), None) => Ok(Self::Host {
                host: normalise_host(&host),
                ports: form.ports,
            }),
            (None, Some(cidr)) => Ok(Self::Cidr {
                cidr: cidr.trim().to_string(),
                ports: form.ports,
            }),
            (Some(_), Some(_)) => Err("an egress entry has both 'host' and 'cidr'".to_string()),
            (None, None) => Err("an egress entry needs 'host' or 'cidr'".to_string()),
        }
    }
}

impl From<EgressEntry> for EgressEntryForm {
    fn from(entry: EgressEntry) -> Self {
        match entry {
            EgressEntry::Host { host, ports } => Self {
                host: Some(host),
                cidr: None,
                ports,
            },
            EgressEntry::Cidr { cidr, ports } => Self {
                host: None,
                cidr: Some(cidr),
                ports,
            },
        }
    }
}

/// Lower case, and each label of an IDN as punycode. A `*.` prefix is kept.
/// A name that cannot be converted stays as written, lower-cased, so that
/// [`EgressEntry::problems`] names it.
fn normalise_host(host: &str) -> String {
    let host = host.trim().to_lowercase();
    let (wildcard, name) = match host.strip_prefix("*.") {
        Some(name) => ("*.", name),
        None => ("", host.as_str()),
    };
    if name.is_ascii() {
        return host;
    }
    match idna::domain_to_ascii(name) {
        Ok(ascii) => format!("{wildcard}{ascii}"),
        Err(_) => host,
    }
}

/// Why `name` is not a host name of RFC 1123 labels, if it is not.
fn host_name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("is blank");
    }
    if name.len() > MAX_TARGET_LEN {
        return Some("is longer than 253 characters");
    }
    for label in name.split('.') {
        if label.is_empty() {
            return Some("has an empty label");
        }
        if label.len() > 63 {
            return Some("has a label longer than 63 characters");
        }
        if !label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Some("has a character other than a-z, 0-9, '-' and '.'");
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Some("has a label that starts or ends with '-'");
        }
    }
    None
}

/// Why `cidr` is not an IPv4 network, if it is not; else the network.
fn parse_ipv4_network(cidr: &str) -> Result<Ipv4Network, &'static str> {
    if cidr.contains(':') {
        return Err("is IPv6: only IPv4 is allowed, because IPv6 egress is always dropped");
    }
    let (address, prefix) = cidr
        .split_once('/')
        .ok_or("is not an IPv4 CIDR such as 10.0.0.0/8")?;
    let address: Ipv4Addr = address
        .parse()
        .map_err(|_| "is not an IPv4 CIDR such as 10.0.0.0/8")?;
    let prefix: u32 = prefix
        .parse()
        .ok()
        .filter(|prefix| *prefix <= 32)
        .ok_or("has a prefix length other than 0-32")?;
    let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    Ok(Ipv4Network {
        address: u32::from(address) & mask,
        mask,
    })
}

/// Why `ports` is not a usable port list, if it is not.
fn ports_problem(ports: &[u32]) -> Option<String> {
    if ports.is_empty() {
        return Some("lists no ports".to_string());
    }
    if ports.len() > MAX_ENTRY_PORTS {
        return Some(format!("lists more than {MAX_ENTRY_PORTS} ports"));
    }
    if let Some(port) = ports.iter().find(|port| !(1..=65535).contains(*port)) {
        return Some(format!("port {port} is not in 1-65535"));
    }
    let mut seen = BTreeSet::new();
    if let Some(port) = ports.iter().find(|port| !seen.insert(**port)) {
        return Some(format!("port {port} is listed twice"));
    }
    None
}

impl EgressEntry {
    /// The ports that the entry allows: [`DEFAULT_HOST_PORT`] for a host
    /// without ports, none for a CIDR without ports. Ports outside 1-65535
    /// are left out.
    pub fn effective_ports(&self) -> Vec<u16> {
        match self {
            Self::Host { ports: None, .. } => vec![DEFAULT_HOST_PORT],
            Self::Host {
                ports: Some(ports), ..
            }
            | Self::Cidr {
                ports: Some(ports), ..
            } => ports
                .iter()
                .filter_map(|port| u16::try_from(*port).ok().filter(|port| *port != 0))
                .collect(),
            Self::Cidr { ports: None, .. } => Vec::new(),
        }
    }

    /// Every problem with the entry, empty when it is usable. Each message
    /// names the entry.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let ports = match self {
            Self::Host { host, ports } => {
                let name = host.strip_prefix("*.").unwrap_or(host);
                if let Some(problem) = host_name_problem(name) {
                    problems.push(format!("host '{host}' {problem}"));
                } else if name.parse::<Ipv4Addr>().is_ok() {
                    problems.push(format!(
                        "host '{host}' is an IP address: write it as a cidr entry with ports"
                    ));
                } else if host.starts_with("*.") && !name.contains('.') {
                    problems.push(format!(
                        "host '{host}' puts the wildcard over a top-level domain: name at least two labels after '*.'"
                    ));
                }
                ports.as_deref()
            }
            Self::Cidr { cidr, ports } => {
                match parse_ipv4_network(cidr) {
                    Err(problem) => problems.push(format!("cidr '{cidr}' {problem}")),
                    Ok(network) if network.mask.count_ones() < MIN_CIDR_PREFIX => {
                        problems.push(format!(
                            "cidr '{cidr}' is wider than /{MIN_CIDR_PREFIX}: list narrower networks"
                        ));
                    }
                    Ok(_) => {}
                }
                if ports.is_none() {
                    problems.push(format!("cidr '{cidr}' needs ports"));
                }
                ports.as_deref()
            }
        };
        if let Some(problem) = ports.and_then(ports_problem) {
            problems.push(format!("'{self}': {problem}"));
        }
        problems
    }
}

/// The shorthand form of the CLI: `host`, `host:22,2222` or
/// `10.0.0.0/8:5432`.
impl fmt::Display for EgressEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (target, ports) = match self {
            Self::Host { host, ports } => (host, ports),
            Self::Cidr { cidr, ports } => (cidr, ports),
        };
        f.write_str(target)?;
        if let Some(ports) = ports {
            let ports: Vec<String> = ports.iter().map(u32::to_string).collect();
            write!(f, ":{}", ports.join(","))?;
        }
        Ok(())
    }
}

/// Reads the CLI shorthand (`host`, `host:22,2222`, `10.0.0.0/8:5432`) into
/// an entry. The error says why the text is not a usable entry.
pub fn parse_shorthand(text: &str) -> Result<EgressEntry, String> {
    let text = text.trim();
    let (target, ports) = match text.rsplit_once(':') {
        // An IPv6 CIDR has colons of its own; `problems` names it.
        Some((target, ports)) if !target.contains(':') => (target, Some(ports)),
        _ => (text, None),
    };
    let ports = ports
        .map(|ports| {
            ports
                .split(',')
                .map(|port| {
                    port.trim()
                        .parse::<u32>()
                        .map_err(|_| format!("'{text}': '{port}' is not a port number"))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let entry = if target.contains('/') {
        EgressEntry::Cidr {
            cidr: target.to_string(),
            ports,
        }
    } else {
        EgressEntry::Host {
            host: normalise_host(target),
            ports,
        }
    };
    let problems = entry.problems();
    if problems.is_empty() {
        Ok(entry)
    } else {
        Err(problems.join("; "))
    }
}

/// The usable entries of one effective allowlist, ready for matching.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist {
    hosts: Vec<(HostPattern, Vec<u16>)>,
    cidrs: Vec<(Ipv4Network, Vec<u16>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    Exact(String),
    /// `*.` and this suffix: exactly one label before it.
    Wildcard(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ipv4Network {
    address: u32,
    mask: u32,
}

impl Allowlist {
    /// The allowlist of `entries`. An entry with problems allows nothing.
    pub fn new<'a>(entries: impl IntoIterator<Item = &'a EgressEntry>) -> Self {
        let mut allowlist = Self::default();
        for entry in entries {
            if !entry.problems().is_empty() {
                continue;
            }
            let ports = entry.effective_ports();
            match entry {
                EgressEntry::Host { host, .. } => {
                    let pattern = match host.strip_prefix("*.") {
                        Some(suffix) => HostPattern::Wildcard(suffix.to_string()),
                        None => HostPattern::Exact(host.clone()),
                    };
                    allowlist.hosts.push((pattern, ports));
                }
                EgressEntry::Cidr { cidr, .. } => {
                    if let Ok(network) = parse_ipv4_network(cidr) {
                        allowlist.cidrs.push((network, ports));
                    }
                }
            }
        }
        allowlist
    }

    /// Whether a host entry allows `name` on `port`. The name is compared
    /// in lower case and without a final dot.
    pub fn allows_name(&self, name: &str, port: u16) -> bool {
        self.listed_ports(name).contains(&port)
    }

    /// Whether a CIDR entry allows `ip` on `port`.
    pub fn allows_cidr(&self, ip: Ipv4Addr, port: u16) -> bool {
        let ip = u32::from(ip);
        self.cidrs
            .iter()
            .any(|(network, ports)| ip & network.mask == network.address && ports.contains(&port))
    }

    /// Every port that the host entries allow for `name`; empty when no
    /// host entry matches it.
    pub fn listed_ports(&self, name: &str) -> BTreeSet<u16> {
        let name = name.to_ascii_lowercase();
        let name = name.strip_suffix('.').unwrap_or(&name);
        self.hosts
            .iter()
            .filter(|(pattern, _)| pattern.matches(name))
            .flat_map(|(_, ports)| ports.iter().copied())
            .collect()
    }
}

impl HostPattern {
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Exact(host) => name == host,
            Self::Wildcard(suffix) => name
                .strip_suffix(suffix.as_str())
                .and_then(|head| head.strip_suffix('.'))
                .is_some_and(|label| !label.is_empty() && !label.contains('.')),
        }
    }
}

/// The file that the controller writes into [`ALLOWLIST_CONFIG_MAP`] under
/// [`ALLOWLIST_FILE_KEY`], and that the filter reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEgressAllowlistFile {
    /// Changes whenever the effective allowlist changes.
    pub revision: String,
    /// The effective allowlist: the owner's entries and the set entries.
    pub entries: Vec<EgressEntry>,
    /// The Narsor server, which the task can always reach.
    pub server: EgressServerEndpoint,
}

/// The Narsor server's host and internal port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressServerEndpoint {
    pub host: String,
    pub port: u16,
}

/// The check of the filter that blocked an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EgressCheckKind {
    Dns,
    Tls,
    Http,
    Tcp,
}

/// Blocked attempts of one task to one target, port and kind, merged: what
/// the filter reports. The server takes the task from the credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressAttempt {
    /// The host name or the IP, or the safe form of [`safe_target`].
    pub target: String,
    pub port: u16,
    pub kind: EgressCheckKind,
    /// How many attempts the record merges, 1 to [`MAX_ATTEMPT_COUNT`].
    pub count: u32,
    pub first_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
}

impl EgressAttempt {
    /// Every rule that the record breaks, empty when it is acceptable. The
    /// messages never repeat the record's text: it comes from the task Pod.
    pub fn problems(&self) -> Vec<&'static str> {
        let mut problems = Vec::new();
        if !target_is_acceptable(&self.target) {
            problems.push(
                "the target is not a host name, an IPv4 address or the safe form of at most 253 characters",
            );
        }
        if self.port == 0 {
            problems.push("the port is 0");
        }
        if !(1..=MAX_ATTEMPT_COUNT).contains(&self.count) {
            problems.push("the count is not in 1-10000");
        }
        if self.first_at > self.last_at {
            problems.push("first_at is after last_at");
        }
        problems
    }
}

/// The body of `POST /egress-filter/v1/attempts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressAttemptReport {
    /// At most [`MAX_REPORT_RECORDS`].
    pub records: Vec<EgressAttempt>,
}

impl EgressAttemptReport {
    /// The first rule that the report breaks, if any. The message never
    /// repeats the report's text.
    pub fn problem(&self) -> Option<&'static str> {
        if self.records.len() > MAX_REPORT_RECORDS {
            return Some("the report has more than 100 records");
        }
        self.records
            .iter()
            .find_map(|record| record.problems().into_iter().next())
    }
}

/// A blocked-attempt record as the server keeps and shows it: the reported
/// attempt and the task that the reporter credential names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressAttemptRecord {
    pub task: TaskId,
    #[serde(flatten)]
    pub attempt: EgressAttempt,
}

/// `target` in a form that the record rules accept: unchanged when it
/// already passes them, else [`SAFE_TARGET_MARKER`] and the lower-cased
/// target with each other character replaced by `-`, truncated to
/// [`MAX_TARGET_LEN`] characters in all. An empty target (the DNS root,
/// after the final dot is removed) becomes the marker and `.`.
pub fn safe_target(target: &str) -> String {
    if target_is_acceptable(target) {
        return target.to_string();
    }
    if target.is_empty() {
        return format!("{SAFE_TARGET_MARKER}.");
    }
    std::iter::once(SAFE_TARGET_MARKER)
        .chain(target.chars().map(|character| {
            let character = character.to_ascii_lowercase();
            if is_host_name_character(character) {
                character
            } else {
                '-'
            }
        }))
        .take(MAX_TARGET_LEN)
        .collect()
}

fn is_host_name_character(character: char) -> bool {
    character.is_ascii_lowercase() || character.is_ascii_digit() || matches!(character, '-' | '.')
}

/// Whether a record's target passes the rules: at most [`MAX_TARGET_LEN`]
/// characters, and host-name characters (optionally after
/// [`SAFE_TARGET_MARKER`]) or an IPv4 address.
fn target_is_acceptable(target: &str) -> bool {
    if target.is_empty() || target.len() > MAX_TARGET_LEN {
        return false;
    }
    if target.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    let name = target.strip_prefix(SAFE_TARGET_MARKER).unwrap_or(target);
    !name.is_empty() && name.chars().all(is_host_name_character)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: serde_json::Value) -> EgressEntry {
        serde_json::from_value(json).unwrap()
    }

    fn allowlist(json: serde_json::Value) -> Allowlist {
        Allowlist::new(&[entry(json)])
    }

    #[test]
    fn a_wildcard_matches_exactly_one_label() {
        let list = allowlist(serde_json::json!({"host": "*.registry.example.org"}));
        for (name, allowed) in [
            ("npm.registry.example.org", true),
            ("NPM.registry.example.org.", true),
            ("registry.example.org", false),
            ("a.b.registry.example.org", false),
            (".registry.example.org", false),
        ] {
            assert_eq!(list.allows_name(name, 443), allowed, "{name}");
        }
    }

    #[test]
    fn a_host_without_ports_allows_only_443() {
        let list = allowlist(serde_json::json!({"host": "api.example.com"}));
        assert!(list.allows_name("api.example.com", 443));
        assert!(!list.allows_name("api.example.com", 80));
        assert!(!list.allows_name("api.example.com", 22));
        assert!(!list.allows_name("other.example.com", 443));
    }

    #[test]
    fn listed_ports_replace_the_default() {
        let list = allowlist(serde_json::json!({"host": "git.internal.example", "ports": [22]}));
        assert!(list.allows_name("git.internal.example", 22));
        assert!(!list.allows_name("git.internal.example", 443));
        assert!(!list.allows_name("git.internal.example", 2222));
        assert_eq!(
            list.listed_ports("git.internal.example"),
            BTreeSet::from([22])
        );
    }

    #[test]
    fn invalid_entries_are_named_in_the_problem() {
        let seventeen: Vec<u32> = (1..=17).collect();
        for (json, named) in [
            (serde_json::json!({"cidr": "10.2.0.0/16"}), "10.2.0.0/16"),
            (
                serde_json::json!({"cidr": "fd00::/8", "ports": [443]}),
                "fd00::/8",
            ),
            (
                serde_json::json!({"host": "a.example", "ports": [0]}),
                "a.example",
            ),
            (
                serde_json::json!({"host": "b.example", "ports": [70000]}),
                "b.example",
            ),
            (
                serde_json::json!({"host": "c.example", "ports": [22, 22]}),
                "c.example",
            ),
            (serde_json::json!({"host": "*.*.x"}), "*.*.x"),
            (serde_json::json!({"host": "a..b"}), "a..b"),
            (serde_json::json!({"host": "-a.example"}), "-a.example"),
            (serde_json::json!({"host": "10.0.0.1"}), "10.0.0.1"),
            (
                serde_json::json!({"cidr": "0.0.0.0/0", "ports": [443]}),
                "0.0.0.0/0",
            ),
            (
                serde_json::json!({"cidr": "10.0.0.0/7", "ports": [443]}),
                "10.0.0.0/7",
            ),
            (serde_json::json!({"host": "*.com"}), "*.com"),
            (
                serde_json::json!({"host": "d.example", "ports": seventeen}),
                "d.example",
            ),
        ] {
            let problems = entry(json.clone()).problems();
            assert_eq!(problems.len(), 1, "{json}: {problems:?}");
            assert!(problems[0].contains(named), "{json}: {problems:?}");
        }
        for json in [
            serde_json::json!({"host": "api.example.com"}),
            serde_json::json!({"host": "*.example.org", "ports": [22, 443]}),
            serde_json::json!({"cidr": "10.2.0.0/16", "ports": [5432]}),
            serde_json::json!({"cidr": "10.0.0.0/8", "ports": [5432]}),
            serde_json::json!({"host": "com"}),
        ] {
            assert_eq!(
                entry(json.clone()).problems(),
                Vec::<String>::new(),
                "{json}"
            );
        }
    }

    #[test]
    fn an_invalid_entry_allows_nothing() {
        let list = allowlist(serde_json::json!({"host": "a..b", "ports": [443]}));
        assert!(!list.allows_name("a..b", 443));
    }

    #[test]
    fn host_names_are_normalised_to_lower_case_and_punycode() {
        for (written, stored) in [
            ("API.Example.com", "api.example.com"),
            ("bücher.example", "xn--bcher-kva.example"),
            ("*.Bücher.example", "*.xn--bcher-kva.example"),
        ] {
            let parsed = entry(serde_json::json!({"host": written}));
            assert_eq!(
                parsed,
                EgressEntry::Host {
                    host: stored.to_string(),
                    ports: None
                }
            );
            assert!(parsed.problems().is_empty(), "{written}");
        }
        let list = allowlist(serde_json::json!({"host": "bücher.example"}));
        assert!(list.allows_name("xn--bcher-kva.example", 443));
    }

    #[test]
    fn a_cidr_entry_allows_only_its_ports_inside_the_range() {
        let list = allowlist(serde_json::json!({"cidr": "10.2.0.0/16", "ports": [5432]}));
        assert!(list.allows_cidr(Ipv4Addr::new(10, 2, 3, 4), 5432));
        assert!(!list.allows_cidr(Ipv4Addr::new(10, 3, 0, 1), 5432));
        assert!(!list.allows_cidr(Ipv4Addr::new(10, 2, 3, 4), 22));
    }

    #[test]
    fn shorthand_and_object_forms_give_the_same_entry() {
        for (shorthand, json) in [
            (
                "API.example.com",
                serde_json::json!({"host": "api.example.com"}),
            ),
            (
                "git.internal.example:22,2222",
                serde_json::json!({"host": "git.internal.example", "ports": [22, 2222]}),
            ),
            (
                "10.0.0.0/8:5432",
                serde_json::json!({"cidr": "10.0.0.0/8", "ports": [5432]}),
            ),
        ] {
            let parsed = parse_shorthand(shorthand).unwrap();
            assert_eq!(parsed, entry(json.clone()), "{shorthand}");
            assert_eq!(serde_json::to_value(&parsed).unwrap(), json);
        }
        for invalid in ["10.0.0.0/8", "host.example:ssh", "a..b"] {
            assert!(parse_shorthand(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn an_unsafe_target_is_written_in_a_form_the_record_rules_accept() {
        let long = "a".repeat(300);
        for target in ["_sip._tcp.example.com", long.as_str(), "Bad\u{0}Host", ""] {
            let safe = safe_target(target);
            let record = attempt(&safe);
            assert!(safe.starts_with(SAFE_TARGET_MARKER), "{safe}");
            assert_eq!(record.problems(), Vec::<&str>::new(), "{safe}");
            assert!(!attempt(target).problems().is_empty(), "{target}");
        }
        for acceptable in ["api.example.com", "10.2.3.4"] {
            assert_eq!(safe_target(acceptable), acceptable);
        }
    }

    #[test]
    fn records_outside_the_rules_are_refused() {
        let mut zero_count = attempt("api.example.com");
        zero_count.count = 0;
        let mut high_count = attempt("api.example.com");
        high_count.count = MAX_ATTEMPT_COUNT + 1;
        let mut zero_port = attempt("api.example.com");
        zero_port.port = 0;
        for record in [zero_count, high_count, zero_port, attempt("")] {
            assert_eq!(record.problems().len(), 1, "{record:?}");
        }
        let full = EgressAttemptReport {
            records: vec![attempt("api.example.com"); MAX_REPORT_RECORDS],
        };
        assert_eq!(full.problem(), None);
        let over = EgressAttemptReport {
            records: vec![attempt("api.example.com"); MAX_REPORT_RECORDS + 1],
        };
        assert!(over.problem().is_some());
    }

    fn attempt(target: &str) -> EgressAttempt {
        let at = DateTime::parse_from_rfc3339("2027-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        EgressAttempt {
            target: target.to_string(),
            port: 443,
            kind: EgressCheckKind::Tls,
            count: 3,
            first_at: at,
            last_at: at,
        }
    }
}
