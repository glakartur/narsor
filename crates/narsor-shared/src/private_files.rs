//! Private state files that more than one program of the same user writes:
//! `0600` from the first byte, replaced atomically, never through a symbolic
//! link, and under a lock.
//!
//! The directory of the files is made with
//! [`prepare_private_dir`](crate::run_paths::prepare_private_dir).

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::DeserializeOwned;

use crate::run_paths::RunDirError;

/// The permissions of every private file.
const FILE_MODE: u32 = 0o600;

/// Why a private file cannot be read, written or locked.
#[derive(Debug, thiserror::Error)]
pub enum PrivateFileError {
    /// The directory is unusable (a symbolic link, another owner…).
    #[error(transparent)]
    Dir(#[from] RunDirError),
    /// The file is a symbolic link.
    #[error(
        "refusing '{0}': it is a symbolic link; remove it so narsor can write the file itself"
    )]
    Symlink(PathBuf),
    /// The file could not be read, written or locked.
    #[error("cannot use '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The file does not hold what this Narsor reads.
    #[error("cannot read '{path}': {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// An exclusive lock on a file, held until dropped. Two locks exclude each
/// other also inside one process.
#[derive(Debug)]
pub struct PrivateFileLock {
    file: File,
}

impl Drop for PrivateFileLock {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned by `self.file`. Closing it would
        // release the lock anyway; unlocking first makes it prompt.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Takes the lock on the file `path`, waiting while another holder has it.
pub fn lock(path: &Path) -> Result<PrivateFileLock, PrivateFileError> {
    acquire(path, libc::LOCK_EX)
        .map(|lock| lock.expect("a blocking flock returns only when it holds the lock"))
}

/// Takes the lock on the file `path` when it is free; `None` while another
/// holder has it.
pub fn try_lock(path: &Path) -> Result<Option<PrivateFileLock>, PrivateFileError> {
    acquire(path, libc::LOCK_EX | libc::LOCK_NB)
}

fn acquire(path: &Path, operation: i32) -> Result<Option<PrivateFileLock>, PrivateFileError> {
    let file = open_no_follow(
        path,
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(FILE_MODE),
    )?;
    loop {
        // SAFETY: `file` owns a valid descriptor for the call.
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            return Ok(Some(PrivateFileLock { file }));
        }
        let source = std::io::Error::last_os_error();
        match source.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => return Ok(None),
            _ => return Err(io(path, source)),
        }
    }
}

/// Replaces the file `path` atomically.
pub fn write(path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(PrivateFileError::Symlink(path.to_path_buf()));
    }
    let temp = temp_path_for(path);
    let written = open_no_follow(
        &temp,
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE),
    )
    .and_then(|mut file| {
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|source| io(&temp, source))
    })
    .and_then(|()| fs::rename(&temp, path).map_err(|source| io(path, source)));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written?;
    if let Some(dir) = path.parent().and_then(|dir| File::open(dir).ok()) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The bytes of `path`; a symbolic link is refused.
pub fn read(path: &Path) -> Result<Vec<u8>, PrivateFileError> {
    let mut bytes = Vec::new();
    open_no_follow(path, OpenOptions::new().read(true))?
        .read_to_end(&mut bytes)
        .map_err(|source| io(path, source))?;
    Ok(bytes)
}

/// The JSON in `path`; a symbolic link is refused.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, PrivateFileError> {
    serde_json::from_slice(&read(path)?).map_err(|source| PrivateFileError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

/// [`read_json`], and the default when the file does not exist.
pub fn read_json_or_default<T: DeserializeOwned + Default>(
    path: &Path,
) -> Result<T, PrivateFileError> {
    match read_json(path) {
        Err(PrivateFileError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(T::default())
        }
        other => other,
    }
}

/// Opens `path` without following a symbolic link at its last component.
fn open_no_follow(path: &Path, options: &mut OpenOptions) -> Result<File, PrivateFileError> {
    options
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|source| {
            if source.raw_os_error() == Some(libc::ELOOP) {
                PrivateFileError::Symlink(path.to_path_buf())
            } else {
                io(path, source)
            }
        })
}

fn io(path: &Path, source: std::io::Error) -> PrivateFileError {
    PrivateFileError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// A temporary file next to `path`, unique per process and write.
fn temp_path_for(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    use super::*;

    #[test]
    fn a_file_is_private_and_a_symbolic_link_is_never_followed() {
        let root = std::env::temp_dir().join(format!("narsor-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let file = root.join("state.json");
        write(&file, b"{}").unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let (elsewhere, link) = (root.join("elsewhere"), root.join("link.json"));
        symlink(&elsewhere, &link).unwrap();
        for error in [read(&link).unwrap_err(), write(&link, b"{}").unwrap_err()] {
            assert!(matches!(error, PrivateFileError::Symlink(_)), "{error}");
        }
        assert!(!elsewhere.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
