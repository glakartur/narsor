//! The server loop that keeps the shared catalog sets up to date (KTD9),
//! and the owner's "update now" (KTD10).
//!
//! ```text
//! start ──> sweep ──> pass ──┬── wait 60 s ──┬──> pass ...
//!                            └── request ────┘   (Notify)
//! pass: read registrations -> remove unregistered -> due sets
//!       -> sync each in turn (one sync at a time)
//! ```
//!
//! The pass is a plain function of `now` ([`CatalogSets::run_pass`]), so a
//! test calls it directly. The loop only runs it on the blocking pool.
//!
//! Requests and the sets being updated are in memory only. Each request has
//! a sequence number; an attempt clears only the requests made before it
//! started, so a request made during an attempt makes the set due again and
//! the owner always gets a fetch that started after the request. A server
//! restart drops open requests; the first pass syncs due sets anyway.
//!
//! Every path that ends an attempt writes the set's status with its next
//! attempt: success, failure, and a panic caught here.
//!
//! The handle also owns the server's SSH host keys of the set fetch: the
//! owner forgets one with [`CatalogSets::forget_host_key`], and the branch
//! listing of a set's repository entry uses them
//! ([`CatalogSets::listing_access`]).

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use narsor_engine::catalog_sets::{
    ReadRegistrations, SetGitFiles, SetStatus, SetSync, SyncTrigger,
};
use narsor_engine::domain::display::{without_unsafe_chars, without_unsafe_chars_multiline};
use narsor_engine::registry::ListingAccess;
use narsor_engine::workspace::known_hosts;
use narsor_protocol::controller::{CatalogSetListResponse, CatalogSetView};
use narsor_shared::git::without_credentials;
use tokio::sync::Notify;

/// How often the loop reads `catalog-sets.yaml` and the set statuses to
/// find a due set. The check is local; git runs only for a due set, at most
/// once a day per set after a success (see `SetSync::due`).
pub const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// Why an update request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateRefusal {
    /// No set is registered under the prefix.
    Unknown(String),
    /// The set is registered, but its registration has problems, so it is
    /// never updated.
    NotUsable {
        prefix: String,
        problems: Vec<String>,
    },
}

impl std::fmt::Display for UpdateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(prefix) => {
                write!(
                    f,
                    "no catalog set is registered under the prefix '{prefix}'"
                )
            }
            Self::NotUsable { prefix, problems } => write!(
                f,
                "the registration of the catalog set '{prefix}' has problems, so it is not \
                 updated: {}",
                problems.join("; ")
            ),
        }
    }
}

/// Why a host key could not be forgotten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgetHostKeyError {
    /// The text names no host.
    InvalidHost(String),
    /// The known-hosts file could not be read or written.
    Store(String),
}

impl std::fmt::Display for ForgetHostKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidHost(reason) => f.write_str(reason),
            Self::Store(reason) => write!(f, "could not change the known-hosts file: {reason}"),
        }
    }
}

/// The host and port of `host` or `[host]:port`, as `ssh` names a host;
/// `None` for text that cannot be a host name in a known-hosts file.
fn parse_host(text: &str) -> Option<(String, u16)> {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest.split_once("]:")?;
            (host, port.parse::<u16>().ok().filter(|port| *port > 0)?)
        }
        None => (text, narsor_shared::git::DEFAULT_SSH_PORT),
    };
    let usable = !host.is_empty()
        && host.len() <= 255
        && !host.starts_with('-')
        && !host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || ",[]/@#*?!".contains(c));
    usable.then(|| (host.to_string(), port))
}

#[derive(Default)]
struct Requests {
    /// The sequence number the next request gets.
    next_sequence: u64,
    /// The open request of each prefix: the sequence number of the latest.
    open: BTreeMap<String, u64>,
    /// The prefixes whose attempt runs now.
    updating: BTreeSet<String>,
    /// Whether the first pass after start has run.
    started: bool,
}

/// The handle the server loop, the owner routes and the sleep verdict
/// share.
pub struct CatalogSets {
    sync: SetSync,
    git: SetGitFiles,
    wake: Notify,
    /// Held for a whole pass: one sync at a time.
    pass: Mutex<()>,
    requests: Mutex<Requests>,
}

impl CatalogSets {
    /// The handle over `sync`, whose fetcher keeps its git files in `git`.
    pub fn new(sync: SetSync, git: SetGitFiles) -> Arc<Self> {
        Arc::new(Self {
            sync,
            git,
            wake: Notify::new(),
            pass: Mutex::new(()),
            requests: Mutex::new(Requests::default()),
        })
    }

    fn requests(&self) -> MutexGuard<'_, Requests> {
        // A panic while the map is held leaves it whole: each change is one
        // insert or remove.
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether an update runs now. The sleep verdict is `busy` then, so the
    /// gateway does not stop the server during a fetch.
    pub fn is_busy(&self) -> bool {
        !self.requests().updating.is_empty()
    }

    /// Records the owner's request to update `prefix`, or every usable
    /// registered set with `None`, and wakes the loop. Does not wait for the
    /// update.
    pub fn request(&self, prefix: Option<&str>) -> Result<(), UpdateRefusal> {
        let registrations = self.sync.read_registrations();
        let prefixes: Vec<String> = match prefix {
            Some(prefix) => {
                let entry = registrations
                    .entries
                    .iter()
                    .find(|entry| entry.set.prefix == prefix)
                    .ok_or_else(|| UpdateRefusal::Unknown(prefix.to_string()))?;
                if !entry.is_usable() {
                    return Err(UpdateRefusal::NotUsable {
                        prefix: prefix.to_string(),
                        problems: entry.problems.clone(),
                    });
                }
                vec![prefix.to_string()]
            }
            None => registrations
                .usable()
                .map(|set| set.prefix.clone())
                .collect(),
        };
        {
            let mut requests = self.requests();
            for prefix in prefixes {
                let sequence = requests.next_sequence;
                requests.next_sequence += 1;
                requests.open.insert(prefix, sequence);
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    /// Forgets every recorded SSH host key of the host `named` (`host` for
    /// port 22, `[host]:port` for another port), so the next fetch records
    /// the key the host has now. Returns the host as `ssh` names it and
    /// whether a key was recorded; the file is left as it is when none was.
    pub fn forget_host_key(&self, named: &str) -> Result<(String, bool), ForgetHostKeyError> {
        let (host, port) = parse_host(named).ok_or_else(|| {
            ForgetHostKeyError::InvalidHost(format!(
                "'{}' is not a host name: give 'host' or '[host]:port'",
                without_unsafe_chars(named)
            ))
        })?;
        let forgotten = known_hosts::remove_host(&self.git.known_hosts, &host, port)
            .map_err(|error| ForgetHostKeyError::Store(error.to_string()))?;
        if forgotten {
            tracing::info!(host = %host, port, "catalog sets: a recorded SSH host key was forgotten");
        }
        Ok((known_hosts::host_pattern(&host, port), forgotten))
    }

    /// The git access of a branch listing of a repository entry that a set
    /// named: none of the server user's own setup, and the host keys of the
    /// set fetch.
    pub fn listing_access(&self) -> ListingAccess {
        ListingAccess::Pinned {
            home: self.git.home.clone(),
            known_hosts: self.git.known_hosts.clone(),
        }
    }

    /// Wakes the loop for a local check now: it reads `catalog-sets.yaml`,
    /// removes unregistered sets and updates only the due ones (for example
    /// a set whose registration changed). Asks for no update and does not
    /// wait for the pass.
    pub fn check(&self) {
        self.wake.notify_one();
    }

    /// One pass at `now`: removes unregistered sets and syncs every due set
    /// in turn, the requested ones first. Returns the status of each set it
    /// synced.
    pub fn run_pass(&self, now: DateTime<Utc>) -> Vec<(String, SetStatus)> {
        let _pass = self
            .pass
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first = !std::mem::replace(&mut self.requests().started, true);
        let registrations = self.sync.read_registrations();
        if let Err(error) = self.sync.remove_unregistered(&registrations) {
            tracing::warn!(error = %error, "could not remove an unregistered catalog set");
        }
        self.drop_requests_of_unusable(&registrations);

        let requested: BTreeSet<String> = self.requests().open.keys().cloned().collect();
        let mut due = self
            .sync
            .due(&registrations, now, &|prefix| requested.contains(prefix));
        // A set an owner asked for goes first: they wait for it.
        due.sort_by_key(|set| !requested.contains(&set.prefix));
        let mut synced = Vec::new();
        for set in due {
            let trigger = if requested.contains(&set.prefix) {
                SyncTrigger::Request
            } else if first {
                SyncTrigger::Start
            } else {
                SyncTrigger::Schedule
            };
            let started_at = {
                let mut requests = self.requests();
                requests.updating.insert(set.prefix.clone());
                requests.next_sequence
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| self.sync.sync_one(set, now, trigger)))
                .unwrap_or_else(|panic| {
                    let problem = format!("the update stopped on an error: {}", panic_text(&panic));
                    tracing::error!(prefix = %set.prefix, %problem, "catalog set update panicked");
                    self.sync.record_failure(set, now, vec![problem])
                });
            {
                let mut requests = self.requests();
                requests.updating.remove(&set.prefix);
                // A request made during this attempt stays: the set is due
                // again.
                if requests
                    .open
                    .get(&set.prefix)
                    .is_some_and(|sequence| *sequence < started_at)
                {
                    requests.open.remove(&set.prefix);
                }
            }
            match outcome {
                Ok(status) => synced.push((set.prefix.clone(), status)),
                Err(error) => tracing::warn!(
                    prefix = %set.prefix,
                    error = %error,
                    "could not write the status of a catalog set"
                ),
            }
        }
        synced
    }

    /// A request for a set that is no longer usable would stay open for
    /// ever; it is dropped.
    fn drop_requests_of_unusable(&self, registrations: &ReadRegistrations) {
        let usable: BTreeSet<&str> = registrations
            .usable()
            .map(|set| set.prefix.as_str())
            .collect();
        self.requests()
            .open
            .retain(|prefix, _| usable.contains(prefix.as_str()));
    }

    /// The registered sets with their copy, status and requests. When the
    /// registration file has problems, the copies of sets it does not name
    /// are listed too: they stay in use until the file is fixed.
    pub fn list(&self) -> CatalogSetListResponse {
        let registrations = self.sync.read_registrations();
        let (open, updating) = {
            let requests = self.requests();
            (requests.open.clone(), requests.updating.clone())
        };
        let flags = |view: &mut CatalogSetView| {
            view.requested = open.contains_key(&view.prefix);
            view.updating = updating.contains(&view.prefix);
        };
        let mut sets: BTreeMap<String, CatalogSetView> = BTreeMap::new();
        for entry in &registrations.entries {
            let mut view = self.view(
                &entry.set.prefix,
                Some(&entry.set.url),
                entry.set.git_ref.as_deref(),
            );
            view.problems.splice(0..0, entry.problems.iter().cloned());
            sets.entry(view.prefix.clone()).or_insert(view);
        }
        if registrations.has_problems() {
            let copies = self.sync.store().prefixes().map(|entries| entries.prefixes);
            for prefix in copies.unwrap_or_default() {
                if let std::collections::btree_map::Entry::Vacant(slot) = sets.entry(prefix) {
                    let view = self.view(slot.key(), None, None);
                    slot.insert(view);
                }
            }
        }
        CatalogSetListResponse {
            sets: sets
                .into_values()
                .map(|mut view| {
                    flags(&mut view);
                    clean(view)
                })
                .collect(),
            problems: registrations
                .problems
                .iter()
                .map(|problem| without_unsafe_chars_multiline(problem))
                .collect(),
        }
    }

    /// The view of `prefix`: the registered URL and ref when there is a
    /// registration, else those of its copy.
    fn view(&self, prefix: &str, url: Option<&str>, git_ref: Option<&str>) -> CatalogSetView {
        let meta = self.sync.store().current(prefix).ok().flatten();
        let status = self.sync.status(prefix);
        let (url, git_ref) = match url {
            Some(url) => (url.to_string(), git_ref.map(str::to_string)),
            None => (
                meta.as_ref()
                    .map(|meta| meta.url.clone())
                    .unwrap_or_default(),
                meta.as_ref().and_then(|meta| meta.git_ref.clone()),
            ),
        };
        CatalogSetView {
            prefix: prefix.to_string(),
            name: meta.as_ref().map(|meta| meta.name.clone()),
            description: meta.as_ref().and_then(|meta| meta.description.clone()),
            url: without_credentials(&url),
            git_ref,
            commit: meta.as_ref().map(|meta| meta.commit.clone()),
            updated_at: meta.as_ref().map(|meta| meta.fetched_at),
            last_attempt_at: status.as_ref().map(|status| status.last_attempt_at),
            next_attempt_at: status.as_ref().map(|status| status.next_attempt_at),
            requested: false,
            updating: false,
            problems: status.map(|status| status.problems).unwrap_or_default(),
        }
    }
}

/// The view with every text cleaned for display.
fn clean(view: CatalogSetView) -> CatalogSetView {
    CatalogSetView {
        prefix: without_unsafe_chars(&view.prefix),
        name: view.name.as_deref().map(without_unsafe_chars),
        description: view
            .description
            .as_deref()
            .map(without_unsafe_chars_multiline),
        url: without_unsafe_chars(&view.url),
        git_ref: view.git_ref.as_deref().map(without_unsafe_chars),
        commit: view.commit.as_deref().map(without_unsafe_chars),
        problems: view
            .problems
            .iter()
            .map(|problem| without_unsafe_chars_multiline(problem))
            .collect(),
        ..view
    }
}

fn panic_text(panic: &Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|text| text.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_string())
}

/// Starts the loop: a sweep of unfinished generations, the first pass at
/// once, then a pass every [`CHECK_INTERVAL`], on an owner's request or on
/// an owner's check. The
/// handle is dropped with the daemon's runtime.
pub fn spawn_loop(sets: Arc<CatalogSets>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let sweep = Arc::clone(&sets);
        match tokio::task::spawn_blocking(move || {
            if let Err(error) = sweep.git.sweep_key_copies() {
                tracing::warn!(%error, "catalog sets: could not remove old SSH key copies");
            }
            sweep.sync.store().sweep()
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "catalog sets: could not sweep old copies")
            }
            Err(error) => tracing::warn!(%error, "catalog sets: the sweep panicked"),
        }
        loop {
            let pass = Arc::clone(&sets);
            // Git and file work: keep it off the async workers.
            if let Err(error) = tokio::task::spawn_blocking(move || pass.run_pass(Utc::now())).await
            {
                tracing::warn!(%error, "catalog sets: a pass panicked");
            }
            tokio::select! {
                _ = tokio::time::sleep(CHECK_INTERVAL) => {}
                _ = sets.wake.notified() => {}
            }
        }
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    //! A fetcher that serves a set without git, and a catalogue that
    //! registers the set `team` under a URL with credentials.

    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};

    use chrono::{DateTime, Utc};
    use narsor_engine::catalog_sets::{FetchError, SetFetcher, SetSync};

    use super::CatalogSets;

    /// The registered URL; the list must never show its token.
    pub(crate) const URL: &str = "https://ci:s3cret@git.example.com/team/catalog.git";
    pub(crate) const SET_FILE: &str = "name: Team tools\nworkflows: [flows/review.yaml]\n";

    pub(crate) fn now() -> DateTime<Utc> {
        "2026-12-19T10:00:00Z".parse().unwrap()
    }

    pub(crate) fn commit(ch: char) -> String {
        ch.to_string().repeat(40)
    }

    /// What the next fetch does.
    #[derive(Clone)]
    pub(crate) enum Answer {
        Serve(String),
        Fail(String),
        Panic,
    }

    /// Holds a fetch until the test lets it go.
    pub(crate) struct Gate {
        arrived: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }

    pub(crate) struct FakeFetcher {
        answer: Mutex<Answer>,
        gate: Mutex<Option<Gate>>,
        calls: AtomicUsize,
    }

    impl FakeFetcher {
        pub(crate) fn serving(commit: &str) -> Arc<Self> {
            Arc::new(Self {
                answer: Mutex::new(Answer::Serve(commit.to_string())),
                gate: Mutex::new(None),
                calls: AtomicUsize::new(0),
            })
        }

        pub(crate) fn answer(&self, answer: Answer) {
            *self.answer.lock().unwrap() = answer;
        }

        pub(crate) fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        /// Holds the next fetch: the first receiver tells that it arrived,
        /// the sender lets it go.
        pub(crate) fn hold_next(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
            let (arrived, arrivals) = mpsc::channel();
            let (release, released) = mpsc::channel();
            *self.gate.lock().unwrap() = Some(Gate {
                arrived,
                release: released,
            });
            (arrivals, release)
        }
    }

    impl SetFetcher for FakeFetcher {
        fn fetch(
            &self,
            _url: &str,
            _git_ref: Option<&str>,
            _credential_file: Option<&Path>,
            target: &Path,
        ) -> Result<String, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.arrived.send(()).unwrap();
                gate.release.recv().unwrap();
            }
            let answer = self.answer.lock().unwrap().clone();
            match answer {
                Answer::Serve(commit) => {
                    std::fs::create_dir_all(target.join("flows")).unwrap();
                    std::fs::write(target.join("narsor-set.yaml"), SET_FILE).unwrap();
                    std::fs::write(target.join("flows/review.yaml"), "name: review\n").unwrap();
                    Ok(commit)
                }
                Answer::Fail(reason) => Err(FetchError::Failed(reason)),
                Answer::Panic => panic!("the fetcher broke"),
            }
        }
    }

    /// A temporary folder, removed at drop.
    pub(crate) struct Scratch(pub(crate) PathBuf);

    impl Scratch {
        pub(crate) fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("narsor-set-loop-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(path.join("catalog")).unwrap();
            Self(path)
        }

        pub(crate) fn catalog(&self) -> PathBuf {
            self.0.join("catalog")
        }

        pub(crate) fn register(&self, text: &str) {
            std::fs::write(self.catalog().join("catalog-sets.yaml"), text).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The handle over `scratch` with the set `team` registered.
    pub(crate) fn team_sets(scratch: &Scratch, fetcher: Arc<FakeFetcher>) -> Arc<CatalogSets> {
        scratch.register(&format!(
            "sets:\n  - prefix: team\n    url: {URL}\n    file: narsor-set.yaml\n"
        ));
        CatalogSets::new(
            SetSync::new(scratch.catalog(), fetcher, None, scratch.0.join("status")),
            narsor_engine::catalog_sets::SetGitFiles::under(&scratch.0.join("status")),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use super::test_support::{commit, now, team_sets, Answer, FakeFetcher, Scratch};
    use super::*;

    const PATIENCE: StdDuration = StdDuration::from_secs(10);

    #[test]
    fn the_first_pass_syncs_a_registered_set_and_a_second_at_the_same_time_fetches_nothing() {
        let scratch = Scratch::new();
        let fetcher = FakeFetcher::serving(&commit('a'));
        let sets = team_sets(&scratch, Arc::clone(&fetcher));

        let first = sets.run_pass(now());
        let second = sets.run_pass(now());

        assert_eq!(first.len(), 1);
        assert!(second.is_empty());
        assert_eq!(fetcher.calls(), 1);
        let view = &sets.list().sets[0];
        assert_eq!(view.commit.as_deref(), Some(commit('a').as_str()));
        assert_eq!(view.updated_at, Some(now()));
    }

    #[test]
    fn a_request_made_during_an_attempt_keeps_the_set_due_and_the_server_busy_while_it_runs() {
        let scratch = Scratch::new();
        let fetcher = FakeFetcher::serving(&commit('a'));
        let sets = team_sets(&scratch, Arc::clone(&fetcher));
        sets.run_pass(now());
        let (arrived, release) = fetcher.hold_next();
        sets.request(Some("team")).unwrap();

        let pass = {
            let sets = Arc::clone(&sets);
            std::thread::spawn(move || sets.run_pass(now()))
        };
        arrived.recv_timeout(PATIENCE).expect("the fetch starts");
        let during = sets.list();
        let busy = sets.is_busy();
        sets.request(Some("team")).unwrap();
        release.send(()).unwrap();
        pass.join().unwrap();

        assert!(busy, "the sleep verdict is busy while a set is fetched");
        assert!(during.sets[0].updating);
        assert!(!sets.is_busy());
        let after = &sets.list().sets[0];
        assert!(
            after.requested,
            "the request came after the attempt started"
        );
        assert!(!after.updating);

        sets.run_pass(now());
        assert_eq!(fetcher.calls(), 3);
        assert!(!sets.list().sets[0].requested);
    }

    #[test]
    fn a_panicking_update_is_a_problem_of_the_set_and_waits_for_its_next_attempt() {
        let scratch = Scratch::new();
        let fetcher = FakeFetcher::serving(&commit('a'));
        fetcher.answer(Answer::Panic);
        let sets = team_sets(&scratch, Arc::clone(&fetcher));

        let synced = sets.run_pass(now());
        sets.run_pass(now());

        assert_eq!(synced.len(), 1);
        let status = &synced[0].1;
        assert!(
            status.problems[0].contains("the fetcher broke"),
            "{status:?}"
        );
        assert_eq!(status.next_attempt_at, now() + chrono::Duration::hours(1));
        assert_eq!(fetcher.calls(), 1, "not due again at the same time");
        assert!(!sets.is_busy());
    }

    #[test]
    fn a_broken_registration_file_is_a_list_problem_and_the_copies_still_show() {
        let scratch = Scratch::new();
        let fetcher = FakeFetcher::serving(&commit('a'));
        let sets = team_sets(&scratch, Arc::clone(&fetcher));
        sets.run_pass(now());

        scratch.register("sets: [ {prefix: team\n");
        sets.run_pass(now() + chrono::Duration::days(2));
        let list = sets.list();

        assert!(!list.problems.is_empty());
        assert_eq!(list.sets.len(), 1);
        assert_eq!(list.sets[0].prefix, "team");
        assert_eq!(list.sets[0].commit.as_deref(), Some(commit('a').as_str()));
    }
}
