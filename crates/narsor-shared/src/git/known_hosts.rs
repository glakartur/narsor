//! A known-hosts file that Narsor owns: find, add and forget the host keys
//! of one host and port.
//!
//! A line names its hosts in its first field (after an `@cert-authority`
//! or `@revoked` marker), separated by commas. A host on port 22 is named
//! `host`, on another port `[host]:port`, as `ssh` writes them. Only plain
//! names are matched: Narsor's SSH command writes them unhashed
//! (`HashKnownHosts=no`). Every change writes a new file and renames it
//! over the old one, so a reader never sees half a file.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use super::DEFAULT_SSH_PORT;

/// The name of `host` and `port` in a known-hosts file.
pub fn host_pattern(host: &str, port: u16) -> String {
    if port == DEFAULT_SSH_PORT {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

/// The host and port of `host` or `[host]:port`, as `ssh` names a host in
/// a known-hosts file; `None` for text that cannot be such a host name.
/// What a forget command accepts.
pub fn parse_host(text: &str) -> Option<(String, u16)> {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest.split_once("]:")?;
            (host, port.parse::<u16>().ok().filter(|port| *port > 0)?)
        }
        None => (text, DEFAULT_SSH_PORT),
    };
    let usable = !host.is_empty()
        && host.len() <= 255
        && !host.starts_with('-')
        && !host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || ",[]/@#*?!".contains(c));
    usable.then(|| (host.to_ascii_lowercase(), port))
}

/// The lines of `file`; none when the file does not exist.
pub fn read_lines(file: &Path) -> io::Result<Vec<String>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(text.lines().map(str::to_string).collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Whether `line` holds a key for `host` and `port`.
pub fn line_names(line: &str, host: &str, port: u16) -> bool {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return false;
    }
    let mut fields = line.split_whitespace();
    let mut names = fields.next().unwrap_or("");
    if names.starts_with('@') {
        names = fields.next().unwrap_or("");
    }
    let wanted = host_pattern(host, port);
    // ssh writes and compares host names in lower case.
    names
        .split(',')
        .any(|name| name.eq_ignore_ascii_case(&wanted))
}

/// The lines of `file` that hold a key for `host` and `port`.
pub fn lines_for_host(file: &Path, host: &str, port: u16) -> io::Result<Vec<String>> {
    Ok(read_lines(file)?
        .into_iter()
        .filter(|line| line_names(line, host, port))
        .collect())
}

/// Adds `lines` at the end of `file` (made with a private folder when
/// missing), in one atomic write. A line with a line break is refused.
pub fn append_lines(file: &Path, lines: &[String]) -> io::Result<()> {
    if lines.iter().any(|line| line.contains(['\n', '\r'])) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a known-hosts line may not contain a line break",
        ));
    }
    let mut all = read_lines(file)?;
    all.extend(
        lines
            .iter()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty()),
    );
    write_atomically(file, &all)
}

/// Removes every line for `host` and `port` from `file` in one atomic
/// write; whether there was one. A missing file has none, and stays missing.
pub fn remove_host(file: &Path, host: &str, port: u16) -> io::Result<bool> {
    let lines = read_lines(file)?;
    let kept: Vec<String> = lines
        .iter()
        .filter(|line| !line_names(line, host, port))
        .cloned()
        .collect();
    if kept.len() == lines.len() {
        return Ok(false);
    }
    write_atomically(file, &kept)?;
    Ok(true)
}

fn write_atomically(file: &Path, lines: &[String]) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let parent = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "known_hosts".to_string());
    let temporary = parent.join(format!(".{name}.{}.tmp", unique_suffix()));
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    let written = (|| {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        fs::rename(&temporary, file)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// A suffix no other write of this or another process uses at the same
/// time: the process id, a counter and the time.
fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "{}-{}-{nanos}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_keys_are_found_and_forgotten_by_host_and_port() {
        let dir = std::env::temp_dir().join(format!("narsor-known-hosts-{}", unique_suffix()));
        let file = dir.join("ssh").join("known_hosts");
        let a = "a ssh-ed25519 AAAAkeyA".to_string();
        let a_2222 = "[a]:2222 ssh-ed25519 AAAAkeyA2222".to_string();
        let b_and_a = "b,a ecdsa-sha2-nistp256 AAAAkeyBA".to_string();
        let b = "@cert-authority b ssh-rsa AAAAkeyB".to_string();

        assert!(!remove_host(&file, "a", 22).unwrap());
        assert!(!file.exists());

        append_lines(&file, &[a.clone(), a_2222.clone()]).unwrap();
        append_lines(&file, &[b_and_a.clone(), b.clone()]).unwrap();
        assert_eq!(
            lines_for_host(&file, "a", 22).unwrap(),
            vec![a.clone(), b_and_a.clone()]
        );
        assert_eq!(
            lines_for_host(&file, "a", 2222).unwrap(),
            vec![a_2222.clone()]
        );
        assert_eq!(
            lines_for_host(&file, "b", 22).unwrap(),
            vec![b_and_a, b.clone()]
        );

        // ssh writes names in lower case; a host is found whatever its case.
        assert_eq!(
            lines_for_host(&file, "A", 2222).unwrap(),
            vec![a_2222.clone()]
        );
        assert_eq!(
            parse_host("[Git.Example.com]:2222"),
            Some(("git.example.com".to_string(), 2222))
        );

        assert!(remove_host(&file, "a", 22).unwrap());
        assert_eq!(read_lines(&file).unwrap(), vec![a_2222, b]);
        assert!(!remove_host(&file, "a", 22).unwrap());

        assert!(append_lines(&file, &["c key\nd key".to_string()]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
