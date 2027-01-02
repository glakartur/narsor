//! The token store of a local controller (KTD10): the secrets the owner
//! stored once with `narsor-cli secret set <name> --runtime runner`, kept for
//! the tasks that need them. The server hands that command to this
//! controller, which writes the store; `narsor-controller local secret set`
//! writes it directly, for the administrator. The automations' directory
//! ([`SecretStore::of_automations`]), which no task reads, follows the same
//! rules.
//!
//! The store is the `secrets` directory of the controller's state. The
//! file rules (modes, atomic writes, names) live in
//! [`narsor_shared::secret_files`]. For each container start,
//! [`SecretStore::copy_into`] copies the entries a task needs into a
//! per-workload directory that is mounted read-only and handed to the
//! runner as `--secrets-dir`. No function here logs or prints a value.

use std::path::Path;

use narsor_shared::automation_secrets::AutomationSecretsDir;
pub use narsor_shared::secret_files::{create_private_dir, value_from_input, SecretError};
use narsor_shared::secret_files::{write_atomically, SecretFiles};

use crate::local::paths::ControllerStatePaths;

/// The token store of one controller, or the directory of the automations'
/// secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretStore {
    files: SecretFiles,
}

impl SecretStore {
    /// The store of the controller whose state is `paths`.
    pub fn of(paths: &ControllerStatePaths) -> Self {
        Self {
            files: SecretFiles::private(paths.secrets_dir()),
        }
    }

    /// The values of the automations' secrets in `secrets`.
    pub fn of_automations(secrets: AutomationSecretsDir) -> Self {
        Self {
            files: SecretFiles::automations(secrets),
        }
    }

    /// The store directory.
    pub fn dir(&self) -> &Path {
        self.files.dir()
    }

    /// Stores `value` under `name`, replacing an earlier value.
    pub fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.files.set(name, value)
    }

    /// Removes the value of `name`; a name with no value is not an error.
    pub fn remove(&self, name: &str) -> Result<(), SecretError> {
        self.files.remove(name)
    }

    /// The names that have a value, sorted.
    pub fn names(&self) -> Result<Vec<String>, SecretError> {
        self.files.names()
    }

    /// The value stored under `name`, or `None` when there is none.
    pub fn read(&self, name: &str) -> Result<Option<String>, SecretError> {
        self.files.read(name)
    }

    /// Copies the entries `names` into `dir` (created with mode 0700, each
    /// file 0600), for a workload's `--secrets-dir`. Every name must be in
    /// the store: when some are not, nothing is copied and the error names
    /// all of them.
    pub fn copy_into<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
        dir: &Path,
    ) -> Result<(), SecretError> {
        let mut values = Vec::new();
        let mut missing = Vec::new();
        for name in names {
            match self.read(name)? {
                Some(value) => values.push((name, value)),
                None => missing.push(name.to_string()),
            }
        }
        if !missing.is_empty() {
            return Err(SecretError::Missing(missing));
        }
        create_private_dir(dir)?;
        for (name, value) in values {
            write_atomically(dir, name, value.as_bytes())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// A temporary directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "narsor-secrets-{label}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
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

    fn store(temp: &TempDir) -> SecretStore {
        SecretStore::of(&ControllerStatePaths::new(&temp.0))
    }

    #[test]
    fn a_stored_value_reads_back_from_private_files() {
        let temp = TempDir::new("set");
        let store = store(&temp);

        store.set("gitlab-token", "first").unwrap();
        store.set("gitlab-token", "glpat-secret").unwrap();

        assert_eq!(
            store.read("gitlab-token").unwrap().as_deref(),
            Some("glpat-secret")
        );
        assert_eq!(store.read("other").unwrap(), None);
        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&store.dir().join("gitlab-token")), 0o600);
        let entries: Vec<_> = fs::read_dir(store.dir()).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temporary file is left behind");
    }

    #[test]
    fn invalid_names_and_empty_values_are_refused() {
        let temp = TempDir::new("refused");
        let store = store(&temp);
        let cases = [
            ("../x", "value", "InvalidName"),
            ("", "value", "InvalidName"),
            (".hidden", "value", "InvalidName"),
            ("a/b", "value", "InvalidName"),
            ("token", "", "EmptyValue"),
        ];
        for (name, value, expected) in cases {
            let error = store.set(name, value).unwrap_err();
            let kind = match error {
                SecretError::InvalidName(_) => "InvalidName",
                SecretError::EmptyValue(_) => "EmptyValue",
                _ => "other",
            };
            assert_eq!(kind, expected, "set({name:?}, {value:?})");
        }
        assert!(matches!(
            store.read("../x"),
            Err(SecretError::InvalidName(_))
        ));
        assert!(!temp.0.join("x").exists());
    }

    #[test]
    fn copying_into_a_workload_directory_names_every_missing_secret() {
        let temp = TempDir::new("copy");
        let store = store(&temp);
        store.set("gitlab-token", "glpat-secret").unwrap();
        let workload = temp.0.join("workload").join("secrets");

        let error = store
            .copy_into(["gitlab-token", "github-token", "npm-token"], &workload)
            .unwrap_err();
        let message = error.to_string();
        assert!(matches!(error, SecretError::Missing(ref names) if names.len() == 2));
        assert!(
            message.contains("narsor-cli secret set github-token --runtime runner"),
            "{message}"
        );
        assert!(
            message.contains("narsor-cli secret set npm-token --runtime runner"),
            "{message}"
        );
        assert!(
            !workload.exists(),
            "nothing is copied when a secret is missing"
        );

        store.copy_into(["gitlab-token"], &workload).unwrap();
        assert_eq!(
            fs::read_to_string(workload.join("gitlab-token")).unwrap(),
            "glpat-secret"
        );
        assert_eq!(mode(&workload), 0o700);
        assert_eq!(mode(&workload.join("gitlab-token")), 0o600);
    }

    #[test]
    fn input_loses_one_trailing_newline_only() {
        let cases = [
            ("token\n", "token"),
            ("token\r\n", "token"),
            ("token", "token"),
            ("token\n\n", "token\n"),
            (" token \n", " token "),
            ("\n", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(value_from_input(input), expected, "{input:?}");
        }
    }
}
