//! The allowlist file that the kubelet refreshes in the filter container.
//!
//! The filter reads the file every [`POLL_INTERVAL`] and swaps the
//! allowlist at once when the file changes. A file that cannot be read or
//! parsed keeps the last good allowlist; before the first good file, only
//! the Narsor server is allowed (fail closed).

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use narsor_model::domain::task_egress::{Allowlist, EgressServerEndpoint, TaskEgressAllowlistFile};

use crate::policy::allowlist_of;

/// How often the filter reads the allowlist file.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// The allowlist that the filter applies now.
#[derive(Debug)]
pub struct CurrentAllowlist {
    current: RwLock<Arc<Allowlist>>,
}

impl CurrentAllowlist {
    /// An allowlist that allows only the Narsor server at `server`.
    pub fn new(server: EgressServerEndpoint) -> Self {
        let file = TaskEgressAllowlistFile {
            revision: String::new(),
            entries: Vec::new(),
            server,
        };
        Self {
            current: RwLock::new(Arc::new(allowlist_of(&file))),
        }
    }

    pub fn get(&self) -> Arc<Allowlist> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Applies the allowlist of `file` from now on.
    pub fn replace_with(&self, file: &TaskEgressAllowlistFile) {
        let allowlist = Arc::new(allowlist_of(file));
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = allowlist;
    }
}

/// Reads the allowlist file into a [`CurrentAllowlist`].
#[derive(Debug)]
pub struct AllowlistFile {
    path: PathBuf,
    current: Arc<CurrentAllowlist>,
    /// What the last read gave, so that an unchanged file is neither parsed
    /// nor logged again.
    last_read: Option<Result<String, String>>,
}

impl AllowlistFile {
    pub fn new(path: PathBuf, current: Arc<CurrentAllowlist>) -> Self {
        Self {
            path,
            current,
            last_read: None,
        }
    }

    /// Reads the file once and swaps the allowlist when the file holds a
    /// new good one.
    pub fn poll(&mut self) {
        let read = std::fs::read_to_string(&self.path).map_err(|error| error.to_string());
        if self.last_read.as_ref() == Some(&read) {
            return;
        }
        match &read {
            Err(error) => tracing::warn!(
                path = %self.path.display(),
                %error,
                "the allowlist file cannot be read; the filter keeps its last good allowlist"
            ),
            Ok(content) => match serde_json::from_str::<TaskEgressAllowlistFile>(content) {
                Ok(file) => {
                    self.current.replace_with(&file);
                    tracing::info!(
                        revision = %file.revision,
                        entries = file.entries.len(),
                        "applied the allowlist file"
                    );
                }
                Err(error) => tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "the allowlist file is not valid; the filter keeps its last good allowlist"
                ),
            },
        }
        self.last_read = Some(read);
    }

    /// Reads the file every [`POLL_INTERVAL`], for ever.
    pub async fn watch(mut self) {
        let mut ticks = tokio::time::interval(POLL_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            self.poll();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = r#"{"host": "narsor-server.ns.svc", "port": 8081}"#;

    fn file_with(host: &str) -> String {
        format!(
            r#"{{"revision": "{host}", "entries": [{{"host": "{host}"}}], "server": {SERVER}}}"#
        )
    }

    #[test]
    fn a_changed_file_replaces_the_allowlist_and_a_broken_one_keeps_the_last_good() {
        let dir =
            std::env::temp_dir().join(format!("narsor-egress-allowlist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("allowlist.json");
        let _ = std::fs::remove_file(&path);
        let current = Arc::new(CurrentAllowlist::new(EgressServerEndpoint {
            host: "narsor-server.ns.svc".to_string(),
            port: 8081,
        }));
        let mut file = AllowlistFile::new(path.clone(), Arc::clone(&current));
        let allows = |host: &str| current.get().allows_name(host, 443);

        file.poll();
        assert!(!allows("a.example.com"), "no file yet: fail closed");
        assert!(current.get().allows_name("narsor-server.ns.svc", 8081));

        for (content, allowed, refused) in [
            (file_with("a.example.com"), "a.example.com", "b.example.com"),
            (file_with("b.example.com"), "b.example.com", "a.example.com"),
            ("{ not json".to_string(), "b.example.com", "a.example.com"),
        ] {
            std::fs::write(&path, &content).unwrap();
            file.poll();
            assert!(allows(allowed), "{content}: {allowed}");
            assert!(!allows(refused), "{content}: {refused}");
        }
        std::fs::remove_file(&path).unwrap();
        file.poll();
        assert!(
            allows("b.example.com"),
            "a missing file keeps the last good"
        );
        let _ = std::fs::remove_dir(&dir);
    }
}
