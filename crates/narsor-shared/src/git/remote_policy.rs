//! The rule for a Git remote a machine reaches on behalf of someone it does
//! not trust: an `https://` URL or an SSH remote (`ssh://[user@]host[:port]/path`
//! or the scp form `[user@]host:path`), to any host. Anything else could
//! read a path of this disk (`file://`, a plain path), make git run a
//! command (`ext::` and other `<transport>::` forms) or give `ssh` an
//! option (a host or path that starts with `-`).
//!
//! The check reads the text as git reads it, not as a URL parser does: to
//! git `https:host/x` is the scp form of an SSH remote to host `https`, and
//! `HTTPS://host/x` is a URL whose scheme git does not know.

use std::net::Ipv6Addr;

/// The port `ssh` uses when a remote names none.
pub const DEFAULT_SSH_PORT: u16 = 22;

/// How git reaches an accepted remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteKind {
    /// An `https://` URL.
    Https,
    /// An SSH remote: the host `ssh` connects to (an IPv6 literal without
    /// its brackets) and the port, [`DEFAULT_SSH_PORT`] when none is named.
    Ssh { host: String, port: u16 },
}

/// How a refusal names the remote and states the rule, for each caller.
pub struct RemoteWording {
    subject: &'static str,
    rule: &'static str,
}

impl RemoteWording {
    /// A repository a task's runner clones, on any controller.
    pub const TASK_REPOSITORY: Self = Self {
        subject: "remote",
        rule: "a task's repository is cloned over https:// or SSH \
               (ssh://host/path or user@host:path) only",
    };

    /// A repository entry of a shared catalog set.
    pub const SET_REPOSITORY: Self = Self {
        subject: "remote of a catalog set repository",
        rule: "a repository of a shared catalog set is cloned over https:// or SSH \
               (ssh://host/path or user@host:path) only",
    };

    /// The server fetching a registered shared catalog set.
    pub const CATALOG_SET: Self = Self {
        subject: "catalog set URL",
        rule: "a shared catalog set is fetched over https:// or SSH \
               (ssh://host/path or user@host:path) only",
    };
}

/// Accepts an `https://` URL or an SSH remote to any host and tells which
/// it is; refuses every other remote with a message in `wording` that does
/// not show the remote's credentials.
pub fn check_git_remote(remote: &str, wording: &RemoteWording) -> Result<RemoteKind, String> {
    classify(remote).map_err(|reason| {
        format!(
            "the {} '{}' {reason}; {}",
            wording.subject,
            without_credentials(remote),
            wording.rule
        )
    })
}

const NOT_ACCEPTED: &str = "is not an https:// or SSH remote";
const OPTION_LIKE: &str = "names a user, host or path that starts with '-', which ssh reads as \
                           an option";

fn classify(remote: &str) -> Result<RemoteKind, &'static str> {
    if remote.is_empty()
        || remote
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(NOT_ACCEPTED);
    }
    let scheme_end = remote
        .char_indices()
        .find(|&(index, c)| !is_scheme_char(index == 0, c))
        .map_or(remote.len(), |(index, _)| index);
    let after_scheme = &remote[scheme_end..];
    // `<transport>::<address>` makes git run `git-remote-<transport>`.
    if scheme_end > 0 && after_scheme.starts_with("::") {
        return Err(NOT_ACCEPTED);
    }
    if scheme_end > 0 && after_scheme.starts_with("://") {
        return match &remote[..scheme_end] {
            "https" => https_url(remote),
            "ssh" => ssh_url(&after_scheme[3..]),
            _ => Err(NOT_ACCEPTED),
        };
    }
    scp_form(remote)
}

/// git's test for a URL scheme character (`is_urlschemechar`).
fn is_scheme_char(first: bool, c: char) -> bool {
    c.is_ascii_alphabetic() || (!first && (c.is_ascii_digit() || matches!(c, '+' | '-' | '.')))
}

fn https_url(remote: &str) -> Result<RemoteKind, &'static str> {
    // A URL parser skips extra slashes (`https:///host`), git does not: an
    // empty authority would make the two read different hosts.
    if remote["https://".len()..].starts_with('/') {
        return Err(NOT_ACCEPTED);
    }
    let url = reqwest::Url::parse(remote).map_err(|_| NOT_ACCEPTED)?;
    match url.host_str() {
        Some(host) if !host.is_empty() => Ok(RemoteKind::Https),
        _ => Err(NOT_ACCEPTED),
    }
}

/// `[user@]host[:port]/path`, the part of an `ssh://` URL after the scheme.
fn ssh_url(rest: &str) -> Result<RemoteKind, &'static str> {
    // git decodes `%XX` in a URL before it reads the host, so an encoded
    // `-` could reach ssh as an option.
    let slash = rest.find('/').ok_or(NOT_ACCEPTED)?;
    let (authority, path) = rest.split_at(slash);
    if authority.contains('%') || path.len() < 2 {
        return Err(NOT_ACCEPTED);
    }
    let (user, host_port) = split_user(authority)?;
    if user.is_some_and(|user| user.contains(':')) {
        // ssh takes no password from the remote.
        return Err(NOT_ACCEPTED);
    }
    let (host, port) = match bracketed(host_port)? {
        Some((host, after)) => (host, after),
        None => match host_port.rsplit_once(':') {
            Some((host, port)) => (plain_host(host)?, Some(port)),
            None => (plain_host(host_port)?, None),
        },
    };
    let port = match port {
        None => DEFAULT_SSH_PORT,
        Some(port) => port_number(port.strip_prefix(':').unwrap_or(port))?,
    };
    Ok(RemoteKind::Ssh { host, port })
}

/// `[user@]host:path`, git's scp form: a colon before the first slash.
fn scp_form(remote: &str) -> Result<RemoteKind, &'static str> {
    // A `[` right at the start or after `@` opens an IPv6 literal, whose
    // colons do not end the host.
    let host_start = remote.find("@[").map_or(0, |at| at + 1);
    let search_from = if remote[host_start..].starts_with('[') {
        host_start + remote[host_start..].find(']').ok_or(NOT_ACCEPTED)?
    } else {
        0
    };
    let colon = remote[search_from..]
        .find(':')
        .map(|index| search_from + index)
        .ok_or(NOT_ACCEPTED)?;
    if remote[..colon].contains('/') {
        // A disk path, which git reads from this machine.
        return Err(NOT_ACCEPTED);
    }
    let (user_host, path) = (&remote[..colon], &remote[colon + 1..]);
    if path.is_empty() {
        return Err(NOT_ACCEPTED);
    }
    if path.starts_with('-') {
        return Err(OPTION_LIKE);
    }
    let (_, host) = split_user(user_host)?;
    let host = match bracketed(host)? {
        Some((host, None)) => host,
        Some((_, Some(_))) => return Err(NOT_ACCEPTED),
        None => plain_host(host)?,
    };
    Ok(RemoteKind::Ssh {
        host,
        port: DEFAULT_SSH_PORT,
    })
}

/// Splits `user@host` at the last `@`, as ssh does.
fn split_user(text: &str) -> Result<(Option<&str>, &str), &'static str> {
    if text.starts_with('-') {
        return Err(OPTION_LIKE);
    }
    match text.rsplit_once('@') {
        Some(("", _)) => Err(NOT_ACCEPTED),
        // Only a plain user name: git reads brackets in the user part as a
        // host (`[h:port]@other:path` connects to `h`), so a bracket or any
        // other character would make Narsor and git see different hosts.
        Some((user, _))
            if !user
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '+' | '-')) =>
        {
            Err(NOT_ACCEPTED)
        }
        Some((user, host)) => Ok((Some(user), host)),
        None => Ok((None, text)),
    }
}

/// An IPv6 literal in brackets and what follows the closing bracket;
/// `None` when `text` does not start with `[`.
fn bracketed(text: &str) -> Result<Option<(String, Option<&str>)>, &'static str> {
    let Some(inner) = text.strip_prefix('[') else {
        return Ok(None);
    };
    let (address, after) = inner.split_once(']').ok_or(NOT_ACCEPTED)?;
    address.parse::<Ipv6Addr>().map_err(|_| NOT_ACCEPTED)?;
    let after = match after {
        "" => None,
        port if port.starts_with(':') => Some(port),
        _ => return Err(NOT_ACCEPTED),
    };
    Ok(Some((address.to_string(), after)))
}

/// A host name or IPv4 address: letters, digits, `.`, `-` and `_`, not
/// starting with `-`.
fn plain_host(host: &str) -> Result<String, &'static str> {
    if host.starts_with('-') {
        return Err(OPTION_LIKE);
    }
    let plain = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if plain {
        // ssh names hosts in lower case (`known_hosts`, its messages).
        Ok(host.to_ascii_lowercase())
    } else {
        Err(NOT_ACCEPTED)
    }
}

fn port_number(text: &str) -> Result<u16, &'static str> {
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(NOT_ACCEPTED);
    }
    match text.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(NOT_ACCEPTED),
    }
}

/// `remote` as a refusal may show it: without a user name or password.
pub fn without_credentials(remote: &str) -> String {
    if let Ok(mut url) = reqwest::Url::parse(remote) {
        if !url.username().is_empty() || url.password().is_some() {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            return url.to_string();
        }
    }
    // What a parser does not see as credentials may still be some.
    match remote.rsplit_once('@') {
        Some((_, host)) => format!("...@{host}"),
        None => remote.to_string(),
    }
}

/// The address of an accepted `remote` without its user name and password,
/// to record it and to compare two of them. [`without_credentials`] is for
/// messages only: it also shortens an `@` in a path, so that two hosts could
/// look the same.
pub fn repository_address(remote: &str) -> String {
    let (scheme, rest) = match remote.find("://") {
        Some(index) => remote.split_at(index + 3),
        None => ("", remote),
    };
    // Without a scheme it is `[user@]host:path`.
    let end = rest
        .find(|c| matches!(c, '/' | '?' | '#') || (scheme.is_empty() && c == ':'))
        .unwrap_or(rest.len());
    let host = rest[..end].rfind('@').map_or(0, |at| at + 1);
    format!("{scheme}{}", &rest[host..])
}

/// Whether `remote` has a login that can be a secret: a password in any URL,
/// or a user name in an `http(s)` one, where a token often stands. The user
/// name of SSH is no secret.
pub fn has_login(remote: &str) -> bool {
    let Some((scheme, rest)) = remote.split_once("://") else {
        return false;
    };
    let login = rest
        .split(['/', '?', '#'])
        .next()
        .and_then(|authority| authority.rsplit_once('@'));
    let is_http = ["http", "https"].contains(&scheme.to_ascii_lowercase().as_str());
    login.is_some_and(|(user, _)| is_http || user.contains(':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_with_a_secret_in_it_is_found_and_an_ssh_user_is_none() {
        for (remote, expected) in [
            ("https://bot:s3cret@git.example/a.git", true),
            ("https://glpat-0123456789@git.example/a.git", true),
            ("ssh://git:s3cret@git.example/a.git", true),
            ("ssh://git@git.example/a.git", false),
            ("git@git.example:team/a.git", false),
            ("https://git.example/a@b.git", false),
            ("/srv/repos/a@b", false),
        ] {
            assert_eq!(has_login(remote), expected, "{remote}");
        }
    }

    #[test]
    fn a_repository_address_keeps_the_host_and_drops_only_the_credentials() {
        for (remote, expected) in [
            ("https://bot:t@k@host/a.git", "https://host/a.git"),
            ("https://host/team@2/a.git", "https://host/team@2/a.git"),
            ("ssh://git@host:2222/a@b.git", "ssh://host:2222/a@b.git"),
            ("git@host:team/a@b.git", "host:team/a@b.git"),
            ("host:a@b.git", "host:a@b.git"),
        ] {
            assert_eq!(repository_address(remote), expected, "{remote}");
        }
    }

    fn ssh(host: &str, port: u16) -> RemoteKind {
        RemoteKind::Ssh {
            host: host.to_string(),
            port,
        }
    }

    fn check(remote: &str) -> Result<RemoteKind, String> {
        check_git_remote(remote, &RemoteWording::CATALOG_SET)
    }

    #[test]
    fn https_and_ssh_remotes_to_any_host_are_accepted_as_git_reads_them() {
        for (remote, expected) in [
            ("https://git.example.com/a.git", RemoteKind::Https),
            ("https://10.0.0.5/a.git", RemoteKind::Https),
            ("https://localhost/a.git", RemoteKind::Https),
            ("https://bot:token@git.example.com/a.git", RemoteKind::Https),
            ("ssh://git@host:2222/a.git", ssh("host", 2222)),
            ("ssh://host/a.git", ssh("host", 22)),
            ("git@host:team/a.git", ssh("host", 22)),
            // ssh names hosts in lower case.
            ("git@Git.Example.com:a.git", ssh("git.example.com", 22)),
            ("ssh://deploy+ci@host/a.git", ssh("host", 22)),
            ("host:a.git", ssh("host", 22)),
            ("ssh://git@[::1]:2222/a.git", ssh("::1", 2222)),
            ("ssh://[fd00::1]/a.git", ssh("fd00::1", 22)),
            ("git@[::1]:a.git", ssh("::1", 22)),
            // To git this is the scp form: host `https`, path `host/x`.
            ("https:host/x", ssh("https", 22)),
        ] {
            assert_eq!(check(remote), Ok(expected), "{remote}");
        }
    }

    #[test]
    fn other_transports_paths_and_ssh_options_are_refused() {
        for remote in [
            "",
            "http://host/a",
            "file:///srv/a",
            "git://host/a",
            "git+ssh://host/a",
            "HTTPS://host/x",
            // git reads a bracket in the user part as the host to reach.
            "[127.0.0.1:2222]@github.com:x",
            "[::1]@github.com:x",
            "ssh://[evil.example]@github.com/x",
            "ssh://a:b@github.com/x",
            "/srv/a",
            "../a",
            "./a:b",
            "~/a",
            "ext::sh -c x",
            "fd::host/a",
            "ssh://-oProxyCommand=x/a",
            "ssh://%2DoProxyCommand=x/a",
            "ssh://user:pass@host/a",
            "ssh://host:99999/a",
            "ssh://host:x/a",
            "ssh://host",
            "-oProxyCommand=x:a",
            "-o@host:a",
            "host:-x",
            "host:",
            "[host:22]:a",
            " https://host/a",
            "https://host\\@x/a",
            "https://host/a\nx",
        ] {
            let error = check(remote).expect_err(remote);
            assert!(error.contains("catalog set URL"), "{remote}: {error}");
        }
    }

    #[test]
    fn a_refusal_names_the_accepted_forms_without_the_remotes_credentials() {
        for remote in [
            "http://user:s3cret@host/a",
            "ssh://user:s3cret@host/a",
            "ftp://user:s3cret@host/a",
        ] {
            let error = check(remote).expect_err(remote);
            assert!(!error.contains("s3cret"), "{error}");
            assert!(error.contains("https:// or SSH"), "{error}");
        }
    }
}
