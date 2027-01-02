//! A directory of secret values, one file per name: the token store of a
//! local controller (`{state}/narsor-controller-local/secrets`, see
//! [`crate::task_secrets`]) and the directory of the automations' secrets
//! ([`AutomationSecretsDir`]). The local controller writes the first, the
//! server the second; both follow the rules here.
//!
//! The directory has mode 0700 and each file 0600. A value is written to a
//! temporary file and renamed over the old one, so a reader never sees half
//! a value. Names follow the secret reference rule of the catalogue
//! ([`is_reference_name`]), so a name can never leave the directory. No
//! function here logs or prints a value, and no error carries one.

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt, MetadataExt as _, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use narsor_protocol::identifier::is_reference_name;

use crate::automation_secrets::AutomationSecretsDir;

/// Mode of a secrets directory.
const DIR_MODE: u32 = 0o700;

/// Mode of every secret file.
const FILE_MODE: u32 = 0o600;

/// Why a secrets directory refused or failed an operation. No variant
/// carries a value.
#[derive(Debug)]
pub enum SecretError {
    /// The name does not follow the secret reference rule.
    InvalidName(String),
    /// The value is empty.
    EmptyValue(String),
    /// The store has no entry for these names.
    Missing(Vec<String>),
    /// The directory may not be used, for this reason.
    Directory(String),
    /// A file operation failed.
    Io { path: PathBuf, source: io::Error },
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretError::InvalidName(name) => write!(
                f,
                "'{name}' is not a secret name: use letters, digits, '-', '_' and '.', not \
                 starting with '.'"
            ),
            SecretError::EmptyValue(name) => {
                write!(
                    f,
                    "the value of secret '{name}' is empty; nothing was stored"
                )
            }
            SecretError::Missing(names) => {
                let commands: Vec<String> = names
                    .iter()
                    .map(|name| format!("`narsor-cli secret set {name} --runtime runner`"))
                    .collect();
                write!(
                    f,
                    "the token store has no secret {}; store it with {}",
                    names
                        .iter()
                        .map(|name| format!("'{name}'"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    commands.join(", ")
                )
            }
            SecretError::Directory(problem) => f.write_str(problem),
            SecretError::Io { path, source } => {
                write!(f, "cannot use {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for SecretError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SecretError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// One directory of secret values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFiles {
    dir: PathBuf,
    /// Set for the automations' secrets, whose directory has rules of its
    /// own (a configured one keeps its mode).
    automations: Option<AutomationSecretsDir>,
}

impl SecretFiles {
    /// The private directory `dir`, created with mode 0700 when needed.
    pub fn private(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            automations: None,
        }
    }

    /// The directory of the automations' secrets.
    pub fn automations(secrets: AutomationSecretsDir) -> Self {
        Self {
            dir: secrets.dir().to_path_buf(),
            automations: Some(secrets),
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Stores `value` under `name`, replacing an earlier value.
    pub fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        check_name(name)?;
        if value.is_empty() {
            return Err(SecretError::EmptyValue(name.to_string()));
        }
        match &self.automations {
            None => create_private_dir(&self.dir)?,
            Some(secrets) => prepare_automation_dir(secrets)?,
        }
        write_atomically(&self.dir, name, value.as_bytes())
    }

    /// Removes the value of `name`. A name with no value is not an error.
    pub fn remove(&self, name: &str) -> Result<(), SecretError> {
        check_name(name)?;
        let path = self.dir.join(name);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(SecretError::Io { path, source }),
        }
    }

    /// The names that have a value, sorted: the regular files whose names
    /// follow the rule. A missing directory holds none.
    pub fn names(&self) -> Result<Vec<String>, SecretError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(SecretError::Io {
                    path: self.dir.clone(),
                    source,
                })
            }
        };
        let io_error = |source| SecretError::Io {
            path: self.dir.clone(),
            source,
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_error)?;
            if !entry.file_type().map_err(io_error)?.is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                if is_reference_name(name) {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        Ok(names)
    }

    /// The value stored under `name`, or `None` when there is none.
    pub fn read(&self, name: &str) -> Result<Option<String>, SecretError> {
        check_name(name)?;
        let path = self.dir.join(name);
        match fs::read_to_string(&path) {
            Ok(value) => Ok(Some(value)),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(SecretError::Io { path, source }),
        }
    }
}

/// The value of a secret as it came on stdin: without one trailing newline
/// (`\n` or `\r\n`), everything else kept.
pub fn value_from_input(input: &str) -> &str {
    input
        .strip_suffix('\n')
        .map(|rest| rest.strip_suffix('\r').unwrap_or(rest))
        .unwrap_or(input)
}

fn check_name(name: &str) -> Result<(), SecretError> {
    if is_reference_name(name) {
        Ok(())
    } else {
        Err(SecretError::InvalidName(name.to_string()))
    }
}

/// Makes the directory of the automations' secrets ready for a new file. A
/// configured one that exists keeps its mode. One of another user is
/// refused, for root too: the server, which runs as that user, could not read
/// the file.
fn prepare_automation_dir(secrets: &AutomationSecretsDir) -> Result<(), SecretError> {
    let dir = secrets.dir();
    if !secrets.is_configured() {
        return secrets
            .prepare_default()
            .map_err(|error| SecretError::Directory(error.to_string()));
    }
    match fs::metadata(dir) {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        Ok(metadata) if metadata.uid() != unsafe { libc::geteuid() } => {
            Err(SecretError::Directory(format!(
                "no permission to store a secret in {}: the directory belongs to another user \
                 (uid {}); it must belong to the user that runs the server",
                dir.display(),
                metadata.uid()
            )))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_private_dir(dir),
        Err(source) => Err(SecretError::Io {
            path: dir.to_path_buf(),
            source,
        }),
    }
}

/// Creates `dir` (and its missing parents) with mode 0700, and narrows an
/// existing one to it.
pub fn create_private_dir(dir: &Path) -> Result<(), SecretError> {
    let io_error = |source| SecretError::Io {
        path: dir.to_path_buf(),
        source,
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(dir)
        .map_err(io_error)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE)).map_err(io_error)
}

/// Writes `contents` to `dir/name` (mode 0600) through a temporary file
/// renamed over it. A valid name never starts with '.', so the temporary
/// name cannot be an entry.
pub fn write_atomically(dir: &Path, name: &str, contents: &[u8]) -> Result<(), SecretError> {
    let target = dir.join(name);
    let temporary = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let _ = fs::remove_file(&temporary);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temporary, &target)
    })();
    written.map_err(|source| {
        let _ = fs::remove_file(&temporary);
        SecretError::Io {
            path: target,
            source,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "narsor-secret-files-{label}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create the directory");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn set_remove_and_names_work_on_private_files() {
        let temp = TempDir::new("names");
        let files = SecretFiles::private(temp.0.join("secrets"));

        files.set("a", "first").unwrap();
        files.set("b", "second").unwrap();
        files.remove("a").unwrap();
        files.remove("a").unwrap();

        assert_eq!(files.names().unwrap(), vec!["b".to_string()]);
        assert_eq!(files.read("b").unwrap().as_deref(), Some("second"));
        assert_eq!(mode(files.dir()), 0o700);
        assert_eq!(mode(&files.dir().join("b")), 0o600);
    }

    #[test]
    fn names_skip_files_that_cannot_be_secret_names() {
        let temp = TempDir::new("skip");
        let files = SecretFiles::private(temp.0.join("secrets"));
        files.set("token", "value").unwrap();
        fs::write(files.dir().join(".tmp-x"), "half").unwrap();
        fs::create_dir(files.dir().join("nested")).unwrap();

        assert_eq!(files.names().unwrap(), vec!["token".to_string()]);
        assert!(SecretFiles::private(temp.0.join("absent"))
            .names()
            .unwrap()
            .is_empty());
    }
}
