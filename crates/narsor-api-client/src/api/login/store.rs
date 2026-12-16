//! The login store: one `0600` JSON file per server URL in the user's
//! cache directory (`~/.cache/narsor/login/<hash>.json`, directory `0700`),
//! refreshed under a file lock before the access token expires.
//!
//! Several processes (the TUI, a CLI command, `narsor-web`) read the same
//! file. When the access token is stale, exactly one of them refreshes:
//! each takes an exclusive lock on `<file>.lock`, re-reads the file, and
//! refreshes only when it is still stale. A provider that rotates refresh
//! tokens with reuse detection (Auth0, Entra) would otherwise revoke the
//! whole login on the second refresh.

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use super::flows::{scope_of, token_request, TokenSet};
use super::LoginError;
use crate::api::client::normalize_base_url;
use crate::api::token::TokenSource;

/// The largest login file read.
const MAX_LOGIN_BYTES: u64 = 64 * 1024;
/// An access token closer than this to its expiry is refreshed first.
const REFRESH_MARGIN_SECS: i64 = 60;
/// How often and how long a process waits for another one's refresh.
const LOCK_RETRY: Duration = Duration::from_millis(100);
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// The format version of the file.
const VERSION: u32 = 1;

/// One login: where it was made and its tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredLogin {
    /// The server the login is for (as given; the file name uses its
    /// normalized form).
    pub server_url: String,
    /// The issuer that issued the tokens.
    pub issuer: String,
    /// The public client id.
    pub client_id: String,
    /// Where the refresh goes: the provider, or the gateway that signed in.
    pub token_endpoint: String,
    /// Where `auth logout` revokes the refresh token, when offered.
    pub revocation_endpoint: Option<String>,
    /// The scopes of the login, sent again with every refresh.
    pub scopes: Vec<String>,
    /// The tokens.
    pub tokens: TokenSet,
}

#[derive(Serialize, Deserialize)]
struct LoginFile {
    version: u32,
    #[serde(flatten)]
    login: StoredLogin,
}

/// The store's directory: `$XDG_CACHE_HOME/narsor/login`, or
/// `$HOME/.cache/narsor/login`.
pub fn default_login_dir() -> Option<PathBuf> {
    let absolute = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_CACHE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".cache")))
        .map(|cache| cache.join("narsor").join("login"))
}

/// The file of `server_url`'s login in `dir`: the first 32 hex characters
/// of the SHA-256 of the normalized URL, so two instances behind path
/// prefixes of one host get two files.
pub fn login_path(dir: &Path, server_url: &str) -> Result<PathBuf, LoginError> {
    let normalized = normalize_base_url(server_url).map_err(LoginError::Config)?;
    let digest = sha2::Sha256::digest(normalized.as_bytes());
    let name: String = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .chars()
        .take(32)
        .collect();
    Ok(dir.join(format!("{name}.json")))
}

/// Writes `login` atomically: a `0700` directory, a `0600` temporary file
/// synced and renamed over `path`.
pub fn save_login(path: &Path, login: &StoredLogin) -> Result<(), LoginError> {
    let io = |what: &str, error: std::io::Error| {
        LoginError::Io(format!("{what} {}: {error}", path.display()))
    };
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| LoginError::Io(format!("{} has no directory", path.display())))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|error| io("cannot create the directory of", error))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|error| io("cannot protect the directory of", error))?;
    let contents = serde_json::to_vec_pretty(&LoginFile {
        version: VERSION,
        login: login.clone(),
    })
    .map_err(|error| LoginError::Io(format!("cannot serialize the login: {error}")))?;
    let suffix: u64 = rand::random();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = dir.join(format!(".{file_name}.{suffix:016x}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| io("cannot create a temporary file for", error))?;
    let result = file
        .write_all(&contents)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, path))
        .map_err(|error| io("cannot write", error));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Reads the login at `path`; `None` when there is none. A file that is not
/// a regular file, not the current user's, readable or writable by anybody
/// else, or larger than 64 KiB is refused.
pub fn load_login(path: &Path) -> Result<Option<StoredLogin>, LoginError> {
    let refused = |reason: &str| LoginError::Io(format!("refusing {}: {reason}", path.display()));
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(refused(&format!("cannot open it: {error}"))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| refused(&format!("cannot read its metadata: {error}")))?;
    if !metadata.is_file() {
        return Err(refused("it is not a regular file"));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(refused("it belongs to another user"));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(refused(
            "other users may read or change it (it must be mode 0600)",
        ));
    }
    if metadata.len() > MAX_LOGIN_BYTES {
        return Err(refused("it is larger than 64 KiB"));
    }
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)
        .map_err(|error| refused(&format!("cannot read it: {error}")))?;
    let stored: LoginFile = serde_json::from_slice(&contents)
        .map_err(|error| refused(&format!("it is not a login file: {error}")))?;
    if stored.version != VERSION {
        return Err(refused(&format!(
            "its version {} is not {VERSION}",
            stored.version
        )));
    }
    Ok(Some(stored.login))
}

/// Removes the login at `path` (and its lock file); `false` when there was
/// none.
pub fn remove_login(path: &Path) -> Result<bool, LoginError> {
    let _ = fs::remove_file(lock_path(path));
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(LoginError::Io(format!(
            "cannot remove {}: {error}",
            path.display()
        ))),
    }
}

/// An access token of the login at `path` that is good for at least another
/// minute and is not `rejected` (the token a server just refused). A stale
/// one is refreshed under the file lock, by one process only.
pub async fn fresh_access_token(path: &Path, rejected: Option<&str>) -> Result<String, LoginError> {
    let login = load_existing(path)?;
    if usable(&login.tokens, rejected) {
        return Ok(login.tokens.access_token);
    }
    let _lock = lock(path).await?;
    // Another process may have refreshed while this one waited.
    let mut login = load_existing(path)?;
    if usable(&login.tokens, rejected) {
        return Ok(login.tokens.access_token);
    }
    let needs_login = || LoginError::NeedsLogin {
        server: login.server_url.clone(),
    };
    let Some(refresh_token) = login.tokens.refresh_token.clone() else {
        return Err(needs_login());
    };
    let scope = scope_of(&login.scopes);
    let refreshed = token_request(
        &login.token_endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("client_id", &login.client_id),
            ("scope", &scope),
        ],
    )
    .await
    .map_err(|error| match error {
        LoginError::Expired => needs_login(),
        other => other,
    })?;
    login.tokens = TokenSet {
        refresh_token: refreshed.refresh_token.or(Some(refresh_token)),
        ..refreshed
    };
    save_login(path, &login)?;
    Ok(login.tokens.access_token)
}

/// Revokes the refresh token of `login` at its revocation endpoint
/// (RFC 7009); `Ok(false)` when there is nothing to revoke or nowhere to.
pub async fn revoke_login(login: &StoredLogin) -> Result<bool, LoginError> {
    let (Some(endpoint), Some(token)) = (
        login.revocation_endpoint.as_deref(),
        login.tokens.refresh_token.as_deref(),
    ) else {
        return Ok(false);
    };
    let response = super::issuer_http()?
        .post(endpoint)
        .form(&[
            ("token", token),
            ("token_type_hint", "refresh_token"),
            ("client_id", login.client_id.as_str()),
        ])
        .send()
        .await
        .map_err(|error| LoginError::Issuer(format!("cannot reach {endpoint}: {error}")))?;
    if response.status().is_success() {
        Ok(true)
    } else if response.status() == reqwest::StatusCode::NOT_IMPLEMENTED {
        // The gateway's answer when its provider cannot revoke.
        Ok(false)
    } else {
        Err(LoginError::Issuer(format!(
            "the revocation endpoint answered {}",
            response.status()
        )))
    }
}

/// The token source of a remote server: `explicit` when given, else the
/// login store's file of `server_url` when there is one.
pub fn choose_token_source(
    explicit: Option<TokenSource>,
    login_dir: Option<&Path>,
    server_url: &str,
) -> Option<TokenSource> {
    explicit.or_else(|| {
        let path = login_path(login_dir?, server_url).ok()?;
        path.exists().then_some(TokenSource::Login(path))
    })
}

fn load_existing(path: &Path) -> Result<StoredLogin, LoginError> {
    load_login(path)?.ok_or_else(|| {
        LoginError::Config(format!(
            "there is no login in {}; run `narsor-cli auth login`",
            path.display()
        ))
    })
}

fn usable(tokens: &TokenSet, rejected: Option<&str>) -> bool {
    tokens.expires_at > Utc::now() + chrono::Duration::seconds(REFRESH_MARGIN_SECS)
        && rejected != Some(tokens.access_token.as_str())
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// An exclusive lock on `<path>.lock`, held until the file is dropped.
async fn lock(path: &Path) -> Result<File, LoginError> {
    let lock_path = lock_path(path);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|error| LoginError::Io(format!("cannot open {}: {error}", lock_path.display())))?;
    let deadline = tokio::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(LOCK_RETRY).await;
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(LoginError::Io(format!(
                    "another process has held {} for 30 s",
                    lock_path.display()
                )))
            }
            Err(fs::TryLockError::Error(error)) => {
                return Err(LoginError::Io(format!(
                    "cannot lock {}: {error}",
                    lock_path.display()
                )))
            }
        }
    }
}
