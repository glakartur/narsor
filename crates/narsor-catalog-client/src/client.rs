//! The approval flow of one instance and one folder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use narsor_api_client::api::CatalogueWriteError;
use narsor_catalog::git::owner::Prompts;
use narsor_catalog::manifest::{content_digest, content_of};
use narsor_catalog::registry::{BranchLister, GitBranchLister, ListingAccess, RepositoryRegistry};
use narsor_catalog::sets::{GitSetFetcher, SetFetcher, SetSync};
use narsor_docker::task_image::definition_hash;
use narsor_protocol::controller::{
    CatalogueCommitRequest, CatalogueContent, CatalogueFileBytes, CatalogueStatusResponse,
    CatalogueVersionId, CatalogueVersionRecord, InstanceId, RuntimeKey, CATALOGUE_INVALID_CODE,
    CATALOGUE_TOO_LARGE_CODE,
};
use narsor_shared::config::Resolved;
use narsor_shared::private_files::PrivateFileLock;
use narsor_shared::qualified_name::set_prefix_problem;

use crate::choice::{Choice, Selection};
use crate::compose::registrations;
use crate::consent::{registration_id, ConsentId};
use crate::draft::{compared_with, draft, upstream_key, Active, Draft, Situation};
use crate::error::Error;
use crate::facts::Facts;
use crate::files::{FileEntry, Files, Version};
use crate::folder::{self, Change, Collected};
use crate::images::{
    need, record_problem, CancelToken, EngineError, EngineSettings, ImageEngine, ImageNeed,
    LocalEngine, RuntimeWork, Work,
};
use crate::job::{Job, JobResult, JobSlot, JobView};
use crate::merge::{merged_base, own_items, plan};
use crate::note::{folder_note, FolderNote};
use crate::overview::{
    BaseView, Conflict, ConflictFile, LastCheckView, LeftOut, MergeReport, NewAddress, Overview,
    OwnConfig, ProblemView, ProposalId, RestorePreview, UnsentView, VersionView,
};
use crate::owner_folder::{registry_refusal, OwnerFolder};
use crate::secrets::{declared_secrets, DeclaredSecret, LocalSecrets};
use crate::server::CatalogueServer;
use crate::shown::Shown;
use crate::sources::source_views;
use crate::state::{
    set_problem_start, source_key, Base, InstanceState, LastCheckState, Merging, StateStore,
    Unsent, UpstreamState,
};

/// Makes the fetcher of catalog sets for a check that may ask or not.
/// Its fetches end when the token is cancelled.
pub type FetcherFor = Arc<dyn Fn(Prompts, CancelToken) -> Arc<dyn SetFetcher> + Send + Sync>;

/// What a [`CatalogueClient`] works with.
#[derive(Clone)]
pub struct ClientOptions {
    /// The state root of this computer (`server.state`).
    pub state_root: PathBuf,
    /// The owner's folder (`client.catalog`).
    pub folder: PathBuf,
    /// How this computer reaches the instance: its URL, or for the local
    /// daemon something that stays the same when its port changes, such as
    /// its state root.
    pub address: String,
    pub server: Arc<dyn CatalogueServer>,
    pub engine: Arc<dyn ImageEngine>,
    /// [`owner_fetcher`], except in a test.
    pub fetcher: FetcherFor,
    /// Where the values of the secrets are when the instance runs on this
    /// computer; `None`: a client cannot see which ones have a value.
    pub local_secrets: Option<LocalSecrets>,
    /// The owner's home directory, for a local file of a set component named
    /// with `~/`; `None`: such a mapping cannot be read.
    pub home: Option<PathBuf>,
}

impl ClientOptions {
    /// The options of a client that `config` configures. `server_url` is the
    /// URL that the owner uses for the instance; `None`: the daemon of this
    /// computer.
    pub fn of(
        config: &Resolved,
        server_url: Option<&str>,
        server: Arc<dyn CatalogueServer>,
    ) -> Self {
        let state_root = config.state_dir().to_path_buf();
        Self {
            // A daemon gets another port at each start, its state root stays.
            address: match server_url {
                Some(url) => url.trim().trim_end_matches('/').to_string(),
                None => format!(
                    "the server of this computer ({})",
                    folder::canonical(&state_root).display()
                ),
            },
            local_secrets: server_url
                .is_none()
                .then(|| LocalSecrets::of(&state_root, config.secrets_dir())),
            state_root,
            folder: config.client_catalog().to_path_buf(),
            server,
            engine: Arc::new(LocalEngine::new(EngineSettings::of(config))),
            fetcher: owner_fetcher(),
            home: std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(PathBuf::from),
        }
    }
}

/// Fetches catalog sets with the owner's own access.
pub fn owner_fetcher() -> FetcherFor {
    Arc::new(|prompts, cancel| {
        Arc::new(GitSetFetcher::with_owner_access(prompts).cancelled_by(cancel))
    })
}

/// The approval flow. A clone is the same client, with the same job.
///
/// Every method reads the present state again, so an answer is never older
/// than the call. Methods that change something hold one lock for each
/// instance, also against other programs, and give [`Error::Busy`] when it is
/// taken.
#[derive(Clone)]
pub struct CatalogueClient {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) options: ClientOptions,
    /// What the set editor read last: the declared slots of one set file.
    pub(crate) last_read: Mutex<Option<crate::set_editor::LastRead>>,
    /// The active version, to load it once.
    active: Mutex<Option<Arc<Active>>>,
    job: JobSlot,
    /// Cancelled by [`CatalogueClient::shutdown`], which puts a new one here.
    /// An action takes it when it begins: a shutdown stops the check that has
    /// it, and an approval that has it does not start any more.
    stop: Mutex<CancelToken>,
    /// Held while a check runs git and scripts.
    checking: Arc<tokio::sync::Mutex<()>>,
    /// Held for reading by each listing of branches, so that
    /// [`CatalogueClient::shutdown`] can wait for all of them.
    listing: Arc<tokio::sync::RwLock<()>>,
}

pub(crate) fn guard<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No code that can panic runs under these locks.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs `work` where it may block.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => Err(Error::disk(error)),
    }
}

impl CatalogueClient {
    pub fn new(options: ClientOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                options,
                last_read: Mutex::new(None),
                active: Mutex::new(None),
                job: Mutex::new(None),
                stop: Mutex::new(CancelToken::default()),
                checking: Arc::default(),
                listing: Arc::default(),
            }),
        }
    }

    // -----------------------------------------------------------------
    // Reading
    // -----------------------------------------------------------------

    /// The present state, with what an approval of `selection` would do. It
    /// runs no script and no git, and writes nothing to the folder.
    pub async fn refresh(&self, selection: &Selection) -> Result<Overview, Error> {
        let status = self.status().await?;
        let store = self.store(&status.instance_id);
        let folder = &self.inner.options.folder;
        let mut overview = Overview {
            instance: status.instance_id.clone(),
            address: Shown::line(&self.inner.options.address),
            folder: Shown::line(folder.to_string_lossy()),
            has_folder: folder::exists(folder),
            has_items: false,
            lacks_catalogue: false,
            left_out: Vec::new(),
            new_address: None,
            active: status.history.last().map(VersionView::from),
            can_restore: status.history.len() > 1,
            base: BaseView::None,
            conflicts: Vec::new(),
            unsent: None,
            last_check: None,
            proposal: None,
            job: self.job(),
            sources: Vec::new(),
        };
        let mut situation = match self.situation(status).await {
            Ok(situation) => situation,
            Err(Error::NewAddress { known, now }) => {
                overview.new_address = Some(NewAddress { known, now });
                overview.lacks_catalogue = lacks_catalogue(&overview);
                return Ok(overview);
            }
            Err(error) => return Err(error),
        };
        let (folder, selection) = (folder.clone(), selection.clone());
        blocking(move || {
            let mut unsent = store.unsent()?;
            // An answer that was lost: the version is active all the same.
            if let Some((sent, id)) = unsent
                .as_ref()
                .and_then(|unsent| Some((unsent, id_in_history(&situation.status, unsent)?)))
            {
                // Without the lock its send can still be running.
                if let Some(_lock) = store.try_job_lock()? {
                    settle(&store, sent, id)?;
                    situation.base = base_of(&store, &folder)?;
                    unsent = None;
                }
            }
            overview.base = situation.base_view();
            overview.last_check = situation.state.last_check.as_ref().map(last_check_view);
            overview.unsent = unsent
                .map(|unsent| unsent_view(&situation, &unsent))
                .transpose()?;
            if let Some(folder) = &situation.folder {
                overview.has_items = !folder.is_empty();
                overview.left_out = folder
                    .left_out
                    .iter()
                    .map(|(path, reason)| LeftOut {
                        path: Shown::line(path),
                        reason: Shown::line(reason),
                    })
                    .collect();
                overview.conflicts = conflicts(&situation, folder);
            }
            // Each source alone: every source, and no new version of a
            // runtime. It is staged before the draft of the selection.
            let every_source = Selection::without_upstream();
            let all = match &situation.folder {
                Some(folder) => Some(draft(&situation, folder, &every_source)?),
                None => None,
            };
            let own = OwnConfig {
                folder: overview.folder.clone(),
                address: overview.address.clone(),
            };
            let state = &situation.state;
            overview.sources = source_views(
                &situation,
                own,
                &overview.conflicts,
                all.as_ref(),
                |prefix| state.source_check(prefix).as_ref().map(last_check_view),
            );
            if let Some(folder) = &situation.folder {
                overview.proposal = Some(match all {
                    Some(all) if selection == every_source => all.proposal,
                    _ => draft(&situation, folder, &selection)?.proposal,
                });
            }
            overview.lacks_catalogue = lacks_catalogue(&overview);
            Ok(overview)
        })
        .await
    }

    /// What the owner must know about the folder before a task is created
    /// (R23); `None`: nothing. It is cheap: one request for the status of the
    /// catalogue, and the files of the folder.
    pub async fn folder_note(&self) -> Result<Option<FolderNote>, Error> {
        let folder = self.inner.options.folder.clone();
        if !folder::exists(&folder) {
            return Ok(None);
        }
        let status = self.status().await?;
        let store = self.store(&status.instance_id);
        let address = self.inner.options.address.clone();
        blocking(move || {
            // The state of an instance with a new address is not used (S7).
            let is_known = store.read()?.address.as_ref() == Some(&address);
            let base = if is_known {
                base_of(&store, &folder)?
            } else {
                None
            };
            let folder = folder::collect(&folder).map_err(Error::disk)?;
            Ok(folder_note(&status, base.as_ref(), &folder))
        })
        .await
    }

    /// The secrets that the active catalogue version declares, with the rules
    /// of the approval: a runtime of the instance's controller must get them.
    /// Empty when the instance has no approved catalogue. Like the approval,
    /// it stages the version in the state of this client.
    pub async fn declared_secrets(&self) -> Result<Vec<DeclaredSecret>, Error> {
        let status = self.status().await?;
        let Some(id) = status.active_id() else {
            return Ok(Vec::new());
        };
        let active = self.active(&self.store(&status.instance_id), id).await?;
        Ok(declared_secrets(&active.facts, status.target.as_ref()))
    }

    /// The branches of the repository `id` (`team/tools`), which a catalog set
    /// of the active version names. Its remote was written by the author of
    /// the set, so git gets nothing of the owner: a private HOME, no SSH
    /// configuration, agent or key, and a known-hosts file of this client.
    /// The server lists the branches of the repositories of the owner.
    pub async fn branches(&self, id: &str) -> Result<Vec<Shown>, Error> {
        let cancel = self.stop_token();
        let situation = self.situation(self.status().await?).await?;
        let listing = self.inner.listing.clone();
        let id = id.to_string();
        blocking(move || {
            let staged = situation.store.stage(&situation.active_files())?;
            let entry = RepositoryRegistry::new(&staged.dir)
                .get(&id)
                .map_err(registry_refusal)?
                .filter(|entry| entry.is_from_set())
                .ok_or_else(|| {
                    Error::refused(format!(
                        "no catalog set of the approved catalogue names a repository '{id}'"
                    ))
                })?;
            let git_dir = situation.store.paths.git_dir();
            let access = ListingAccess::Pinned {
                home: git_dir.join("git-home"),
                known_hosts: git_dir.join("known_hosts"),
            };
            // Before git looks at the token: `shutdown` cancels first and
            // then waits here.
            let _listing = listing.blocking_read();
            let branches = GitBranchLister::default()
                .cancelled_by(cancel)
                .list_branches(&entry.remote, &access)
                .map_err(|error| Error::refused(error.to_string()))?;
            Ok(branches.iter().map(Shown::line).collect())
        })
        .await
    }

    /// The owner's folder, to change it.
    pub fn owner_folder(&self) -> OwnerFolder {
        OwnerFolder::new(&self.inner.options.folder)
    }

    /// Everything a decision needs, as it is now.
    pub(crate) async fn present(&self) -> Result<Situation, Error> {
        self.situation(self.status().await?).await
    }

    pub(crate) fn store(&self, instance: &InstanceId) -> StateStore {
        StateStore::new(&self.inner.options.state_root, instance)
    }

    pub(crate) async fn status(&self) -> Result<CatalogueStatusResponse, Error> {
        Ok(self.inner.options.server.status().await?)
    }

    /// Reads everything a decision needs. The state of an instance with a new
    /// address is not used.
    async fn situation(&self, status: CatalogueStatusResponse) -> Result<Situation, Error> {
        let store = self.store(&status.instance_id);
        let state = store.read()?;
        let address = &self.inner.options.address;
        match &state.address {
            Some(known) if known != address => {
                return Err(Error::NewAddress {
                    known: Shown::line(known),
                    now: Shown::line(address),
                })
            }
            Some(_) => {}
            None => store.update(|state| state.address = Some(address.clone()))?,
        }
        let active = match status.active_id() {
            Some(id) => Some(self.active(&store, id).await?),
            None => None,
        };
        let folder = self.inner.options.folder.clone();
        let base_store = store.clone();
        let (base, folder) = blocking(move || {
            let collected = folder::exists(&folder)
                .then(|| folder::collect(&folder).map_err(Error::disk))
                .transpose()?;
            Ok((base_of(&base_store, &folder)?, collected))
        })
        .await?;
        let images = active.as_ref().map(|active: &Arc<Active>| {
            let images = &active.version.manifest.content.images;
            images.clone()
        });
        let (engine, cancel) = (self.inner.options.engine.clone(), self.stop_token());
        let gone_images = blocking(move || {
            let images = images.into_iter().flatten();
            Ok(images
                .filter(|(_, record)| engine.is_gone(record, &cancel))
                .map(|(key, _)| key)
                .collect())
        })
        .await?;
        Ok(Situation {
            store,
            status,
            active,
            state,
            base,
            folder,
            now: Utc::now(),
            local_secrets: self.inner.options.local_secrets.clone(),
            home: self.inner.options.home.clone(),
            gone_images,
        })
    }

    async fn active(
        &self,
        store: &StateStore,
        id: &CatalogueVersionId,
    ) -> Result<Arc<Active>, Error> {
        if let Some(active) = guard(&self.inner.active).clone() {
            if active.version.id == *id {
                return Ok(active);
            }
        }
        let active = Arc::new(self.load(store, id).await?);
        *guard(&self.inner.active) = Some(active.clone());
        Ok(active)
    }

    /// Downloads and checks the version `id`.
    async fn load(&self, store: &StateStore, id: &CatalogueVersionId) -> Result<Active, Error> {
        let response = self.inner.options.server.version(id.number).await?;
        let version =
            Version::checked(id, response).map_err(|why| Error::Server(Shown::line(why)))?;
        let store = store.clone();
        blocking(move || {
            let staged = store.stage(&version.files)?;
            let facts = Facts::read(&staged.dir, &version.files);
            Ok(Active { version, facts })
        })
        .await
    }

    /// Starts an operation: the lock, then the state as it is under the lock.
    async fn begin(&self) -> Result<(PrivateFileLock, Situation), Error> {
        let status = self.status().await?;
        let lock = self
            .store(&status.instance_id)
            .try_job_lock()?
            .ok_or(Error::Busy)?;
        // The status again: the holder before could have changed it.
        let situation = self.present().await?;
        Ok((lock, situation))
    }

    // -----------------------------------------------------------------
    // Consent, address, skips
    // -----------------------------------------------------------------

    /// Records the consent of the owner for `ids`, which were
    /// [waiting](crate::Proposal::waiting) with this `selection`. Something
    /// that is not waiting now is refused: its content changed.
    pub async fn agree(&self, selection: &Selection, ids: &[ConsentId]) -> Result<(), Error> {
        let situation = self.present().await?;
        let (ids, selection) = (ids.to_vec(), selection.clone());
        blocking(move || {
            let draft = draft(&situation, require_folder(&situation)?, &selection)?;
            record_consents(&situation.store, &draft, &ids)
        })
        .await
    }

    /// Uses the stored state of the instance with its new address (S7), which
    /// is the one that the owner saw as `seen`.
    pub async fn accept_address(&self, seen: &NewAddress) -> Result<(), Error> {
        let status = self.status().await?;
        let address = &self.inner.options.address;
        let mut is_same = false;
        self.store(&status.instance_id).update(|state| {
            is_same = state.address.as_ref().is_some_and(|known| {
                known != address
                    && Shown::line(known) == seen.known
                    && Shown::line(address) == seen.now
            });
            if is_same {
                state.address = Some(address.clone());
            }
        })?;
        is_same.then_some(()).ok_or(Error::Changed)
    }

    /// Hides the present upstream versions of `runtimes` until others come:
    /// those of the proposal that the owner saw as `seen`, with the same
    /// `selection`.
    pub async fn skip_upstream(
        &self,
        seen: &ProposalId,
        selection: &Selection,
        runtimes: &[RuntimeKey],
    ) -> Result<(), Error> {
        let situation = self.present().await?;
        let (seen, selection) = (seen.clone(), selection.clone());
        let runtimes = runtimes.to_vec();
        blocking(move || {
            let draft = draft(&situation, require_folder(&situation)?, &selection)?;
            if draft.proposal.id != seen {
                return Err(Error::Changed);
            }
            let key_in = |state: &InstanceState, runtime: &RuntimeKey| {
                let found = state.upstream.get(runtime)?;
                Some(upstream_key(&found.changes))
            };
            let mut is_same = true;
            situation.store.update(|state| {
                // A check can have ended after the situation was read.
                is_same = runtimes
                    .iter()
                    .all(|runtime| key_in(state, runtime) == key_in(&situation.state, runtime));
                if !is_same {
                    return;
                }
                for runtime in &runtimes {
                    if let Some(key) = key_in(state, runtime) {
                        state.skipped.insert(runtime.clone(), key);
                    }
                }
            })?;
            is_same.then_some(()).ok_or(Error::Changed)
        })
        .await
    }

    // -----------------------------------------------------------------
    // The check for new versions
    // -----------------------------------------------------------------

    /// Fetches the catalog sets and reads the versions of the tools. Only
    /// what has the consent of the owner is fetched or run.
    pub async fn check(&self, prompts: Prompts) -> Result<LastCheckView, Error> {
        self.check_scope(CheckScope::All, prompts).await
    }

    /// [`Self::check`] of one source: the own catalogue reads the versions
    /// of the tools and fetches no set, a set is fetched alone and reads no
    /// version. It gives and records the last check of that source; only a
    /// check of everything is the last check that the automatic check
    /// counts from.
    pub async fn check_scope(
        &self,
        scope: CheckScope,
        prompts: Prompts,
    ) -> Result<LastCheckView, Error> {
        let cancel = self.stop_token();
        let (lock, situation) = self.begin().await?;
        self.run_check(lock, situation, scope, prompts, cancel)
            .await
    }

    /// [`Self::check`] in the background when the last one is older than
    /// `interval`; `None` when it is not due. It never asks. With a new
    /// address it does not run.
    pub async fn check_if_due(
        &self,
        interval: Option<Duration>,
    ) -> Result<Option<LastCheckView>, Error> {
        let status = self.status().await?;
        let last = self.store(&status.instance_id).read()?.last_check;
        if !is_due(Utc::now(), last.map(|last| last.at), interval) {
            return Ok(None);
        }
        match self.check(Prompts::Never).await {
            Ok(checked) => Ok(Some(checked)),
            // Another program checks right now, or the owner must answer.
            Err(Error::Busy | Error::NewAddress { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn run_check(
        &self,
        lock: PrivateFileLock,
        mut situation: Situation,
        scope: CheckScope,
        prompts: Prompts,
        cancel: CancelToken,
    ) -> Result<LastCheckView, Error> {
        let fetcher = (self.inner.options.fetcher)(prompts, cancel.clone());
        let engine = self.inner.options.engine.clone();
        let checking = self.inner.checking.clone();
        blocking(move || {
            let _lock = lock;
            let only = match &scope {
                CheckScope::Set(prefix) => Some(registered_set(&situation, prefix)?),
                _ => None,
            };
            // Before the first look at the token: `shutdown` cancels first
            // and then takes it.
            let _checking = checking.blocking_lock();
            let mut problems = match scope {
                CheckScope::Own => Vec::new(),
                _ => fetch_sets(&situation, fetcher, &cancel, only.as_deref())?,
            };
            situation.state = situation.store.read()?;
            let found = match scope {
                CheckScope::Set(_) => BTreeMap::new(),
                _ => {
                    let mut own = Vec::new();
                    let found = read_upstream(&situation, engine.as_ref(), cancel, &mut own)?;
                    problems.extend(own.into_iter().map(|problem| (None, problem)));
                    found
                }
            };
            let at = situation.now;
            let of = |prefix: Option<&str>| LastCheckState {
                at,
                problems: problems
                    .iter()
                    .filter(|(source, _)| source.as_deref() == prefix)
                    .map(|(_, problem)| problem.clone())
                    .collect(),
            };
            let folder = situation.folder.as_ref().map(|folder| &folder.files);
            let registered = folder.map(registered_prefixes).unwrap_or_default();
            let (view, records) = match &scope {
                CheckScope::All => {
                    let whole = LastCheckState {
                        at,
                        problems: problems
                            .iter()
                            .map(|(_, problem)| problem.clone())
                            .collect(),
                    };
                    let mut records = vec![(source_key(None), of(None))];
                    for prefix in &registered {
                        records.push((source_key(Some(prefix)), of(Some(prefix))));
                    }
                    (whole, records)
                }
                CheckScope::Own => (of(None), vec![(source_key(None), of(None))]),
                CheckScope::Set(prefix) => {
                    let record = of(Some(prefix));
                    (record.clone(), vec![(source_key(Some(prefix)), record)])
                }
            };
            let shown = last_check_view(&view);
            situation.store.update(|state| {
                if scope == CheckScope::All {
                    state.last_check = Some(view);
                    // The sets that are no longer registered go.
                    state.checks.clear();
                } else if state.checks.is_empty() {
                    // A state file of an older client: the other sources
                    // keep the last whole check as their own record.
                    let sources = std::iter::once(None)
                        .chain(registered.iter().map(|prefix| Some(prefix.as_str())));
                    let kept: Vec<_> = sources
                        .filter_map(|prefix| {
                            Some((source_key(prefix), state.source_check(prefix)?))
                        })
                        .collect();
                    state.checks.extend(kept);
                }
                state.checks.extend(records);
                state.upstream.extend(found);
            })?;
            Ok(shown)
        })
        .await
    }

    // -----------------------------------------------------------------
    // The approval
    // -----------------------------------------------------------------

    /// Starts the approval of exactly what the owner saw as `seen`, with the
    /// same `selection`. `agreed` are the consents that the same confirmation
    /// gives. The job goes on when the caller stops waiting
    /// ([`Self::wait_job`]).
    pub async fn approve(
        &self,
        seen: &ProposalId,
        selection: &Selection,
        agreed: &[ConsentId],
    ) -> Result<(), Error> {
        let stop = self.stop_token();
        let (lock, situation) = self.begin().await?;
        let has_own_folder = selection.includes(&Choice::Own);
        let (seen, selection, agreed) = (seen.clone(), selection.clone(), agreed.to_vec());
        let folder = folder::canonical(&self.inner.options.folder);
        let (situation, draft) = blocking(move || {
            let draft = draft(&situation, require_folder(&situation)?, &selection)?;
            if draft.proposal.id != seen {
                return Err(Error::Changed);
            }
            if !draft.proposal.blockers.is_empty() {
                return Err(Error::Refused(draft.proposal.blockers.clone()));
            }
            let missing: Vec<Shown> = draft
                .proposal
                .needed_consents()
                .filter(|waiting| !agreed.contains(&waiting.id))
                .map(|waiting| {
                    Shown::line(format!(
                        "{} waits for your consent to run its scripts on this computer",
                        waiting.item
                    ))
                })
                .collect();
            if !missing.is_empty() {
                return Err(Error::Refused(missing));
            }
            record_consents(&situation.store, &draft, &agreed)?;
            Ok((situation, draft))
        })
        .await?;
        let job = Arc::new(Job::new());
        self.set_job(&job, &stop)?;
        let approval = Approval {
            has_own_folder,
            folder,
            engine: self.inner.options.engine.clone(),
            server: self.inner.options.server.clone(),
            situation,
            job,
        };
        tokio::spawn(async move {
            let result = approval.run(draft).await;
            // Before the result: who waits for it can start the next action.
            drop(lock);
            approval.job.finish(result);
        });
        Ok(())
    }

    /// The approval that runs, or the last one of this program.
    pub fn job(&self) -> Option<JobView> {
        guard(&self.inner.job).as_ref().map(|job| job.view())
    }

    /// Follows the job of [`Self::job`]: each change of its view.
    pub fn follow_job(&self) -> Option<tokio::sync::watch::Receiver<JobView>> {
        guard(&self.inner.job).as_ref().map(|job| job.subscribe())
    }

    /// Waits for the end of the job, if there is one.
    pub async fn wait_job(&self) -> Option<JobResult> {
        let mut view = self.follow_job()?;
        let finished = view.wait_for(|view| view.result.is_some()).await.ok()?;
        finished.result.clone()
    }

    /// Stops the running approval. `false`: there is none, or its version is
    /// being sent already.
    pub fn cancel(&self) -> bool {
        guard(&self.inner.job)
            .as_ref()
            .is_some_and(|job| job.is_running() && job.cancel.cancel())
    }

    /// Stops what can be stopped and waits until nothing that this client
    /// started runs any more: the job with its builds, a check with its git
    /// and its scripts, and a listing of branches. Call it before the program ends, also after a
    /// signal ([`Self::until_signal`]). A version that is being sent is sent
    /// to the end.
    pub async fn shutdown(&self) {
        std::mem::take(&mut *guard(&self.inner.stop)).cancel();
        self.cancel();
        self.wait_job().await;
        let _checking = self.inner.checking.lock().await;
        let _listing = self.inner.listing.write().await;
    }

    pub(crate) fn stop_token(&self) -> CancelToken {
        guard(&self.inner.stop).clone()
    }

    /// Makes `job` the one of this client, unless a [`Self::shutdown`] came
    /// after `stop` was taken: it could have looked for a job already.
    fn set_job(&self, job: &Arc<Job>, stop: &CancelToken) -> Result<(), Error> {
        let mut slot = guard(&self.inner.job);
        if stop.is_cancelled() {
            return Err(Error::refused("the program is ending"));
        }
        *slot = Some(job.clone());
        Ok(())
    }

    // -----------------------------------------------------------------
    // A finished version that was not sent
    // -----------------------------------------------------------------

    /// Sends the finished version that the owner saw, which was built at
    /// `built_at`, as it was approved, also when the folder has changed since.
    /// The result is that of the [job](Self::wait_job).
    pub async fn send_unsent(&self, built_at: DateTime<Utc>) -> Result<(), Error> {
        let stop = self.stop_token();
        let (lock, situation) = self.begin().await?;
        let (situation, unsent) = blocking(move || {
            let unsent = seen_unsent(&situation.store, built_at)?;
            // The server answers a repeated send with the version it has.
            if id_in_history(&situation.status, &unsent).is_none() {
                unsent_facts(&situation, &unsent, &unsent_files(&unsent))?
                    .map_err(Error::refused)?;
            }
            Ok((situation, unsent))
        })
        .await?;
        let job = Arc::new(Job::new());
        job.cancel.seal();
        job.sending();
        self.set_job(&job, &stop)?;
        let server = self.inner.options.server.clone();
        tokio::spawn(async move {
            let result = send(server.as_ref(), &situation.store, &unsent).await;
            drop(lock);
            job.finish(result);
        });
        Ok(())
    }

    /// Forgets the finished version that the owner saw, which was built at
    /// `built_at`.
    pub async fn discard_unsent(&self, built_at: DateTime<Utc>) -> Result<(), Error> {
        let (lock, situation) = self.begin().await?;
        blocking(move || {
            let _lock = lock;
            seen_unsent(&situation.store, built_at)?;
            Ok(situation.store.remove_unsent()?)
        })
        .await
    }

    // -----------------------------------------------------------------
    // More than one computer
    // -----------------------------------------------------------------

    /// Brings the changes of the active version into the folder. Own changes
    /// stay, and an item that both sides changed becomes a conflict.
    pub async fn merge(&self) -> Result<MergeReport, Error> {
        let (lock, situation) = self.begin().await?;
        let folder = self.inner.options.folder.clone();
        blocking(move || {
            let _lock = lock;
            let base = match (situation.base_view(), &situation.base) {
                (BaseView::Current { .. }, _) => return Ok(MergeReport::default()),
                (BaseView::Newer { .. }, Some(base)) => base.clone(),
                (BaseView::OtherHistory { number }, _) => {
                    return Err(Error::refused(format!(
                        "the server does not know version {number}, which this folder is based \
                         on: it has an older or another history. Nothing was written"
                    )))
                }
                _ => {
                    return Err(Error::refused(
                        "this folder is not based on a version of the instance: download the \
                         approved catalogue instead",
                    ))
                }
            };
            let mine = require_folder(&situation)?;
            bring(&situation, &folder, mine, base)
        })
        .await
    }

    /// Writes the approved catalogue into the folder, which is made when it
    /// does not exist. In a folder with files only what is missing is
    /// written; an item that is different becomes a conflict.
    pub async fn download(&self) -> Result<MergeReport, Error> {
        let (lock, situation) = self.begin().await?;
        let folder = self.inner.options.folder.clone();
        blocking(move || {
            let _lock = lock;
            let id = situation
                .status
                .active_id()
                .ok_or_else(|| Error::refused("the instance has no approved catalogue yet"))?
                .clone();
            let empty = Collected::default();
            let mine = situation.folder.as_ref().unwrap_or(&empty);
            if !mine.is_empty() && situation.base.is_some() {
                return Err(Error::refused(
                    "the folder already belongs to a version of this instance: merge the active \
                     version, or download into an empty folder",
                ));
            }
            let base = Base {
                folder: PathBuf::new(),
                id,
                files: Files::new(),
                merging: None,
            };
            bring(&situation, &folder, mine, base)
        })
        .await
    }

    /// Closes the conflict of `item`: the own version in the folder, as the
    /// owner left it, is the one to approve. The base becomes the merged
    /// version when no conflict is left.
    pub async fn resolve(&self, item: &str) -> Result<(), Error> {
        let (_lock, situation) = self.begin().await?;
        let not_open = || Error::refused(format!("'{item}' is not an open conflict"));
        let mut base = situation.base.ok_or_else(not_open)?;
        let mut merging = base.merging.take().ok_or_else(not_open)?;
        let key = merging
            .open
            .iter()
            .find(|key| *key == item || Shown::line(key).as_str() == item)
            .cloned()
            .ok_or_else(not_open)?;
        merging.open.remove(&key);
        base.files = merged_base(&base.files, &merging.files, &merging.open);
        if merging.open.is_empty() {
            base.id = merging.target;
        } else {
            base.merging = Some(merging);
        }
        Ok(situation.store.write_base(&base)?)
    }

    /// What [`Self::restore`] would change.
    pub async fn restore_preview(&self) -> Result<RestorePreview, Error> {
        let situation = self.present().await?;
        let (expected, record, previous) = self.previous(&situation).await?;
        blocking(move || {
            Ok(RestorePreview {
                expected,
                previous: VersionView::from(&record),
                sources: situation.differences_of_version(&previous.version.files, &previous.facts),
            })
        })
        .await
    }

    /// The version before the active one, with the id of the active one.
    async fn previous(
        &self,
        situation: &Situation,
    ) -> Result<(CatalogueVersionId, CatalogueVersionRecord, Active), Error> {
        let [.., record, active] = situation.status.history.as_slice() else {
            return Err(Error::refused("there is no previous version to restore"));
        };
        let previous = self.load(&situation.store, &record.id).await?;
        Ok((active.id.clone(), record.clone(), previous))
    }

    /// Activates the content of the previous version again. `expected` is
    /// the active version of the [preview](Self::restore_preview). The folder
    /// does not change: what it has beside the restored version is an own
    /// change from now on.
    pub async fn restore(
        &self,
        expected: &CatalogueVersionId,
    ) -> Result<CatalogueVersionId, Error> {
        let (_lock, situation) = self.begin().await?;
        if let Some(active) = &situation.active {
            if was_restored(&situation.status, expected) {
                // The answer of an earlier try was lost.
                self.settle_restore(&situation, &active.version.id, &active.version.files)?;
                return Ok(active.version.id.clone());
            }
        }
        let (active, _, previous) = self.previous(&situation).await?;
        if active != *expected {
            return Err(Error::Changed);
        }
        let answer = match self.inner.options.server.restore(expected).await {
            Ok(answer) => answer,
            Err(CatalogueWriteError::Refused(refusal)) => {
                return Err(Error::refused(refusal.message))
            }
            Err(error) => return Err(error.into()),
        };
        let id = answer.version.id;
        self.settle_restore(&situation, &id, &previous.version.files)?;
        Ok(id)
    }

    /// Makes the restored version `id` the base of the folder, without a
    /// merge.
    fn settle_restore(
        &self,
        situation: &Situation,
        id: &CatalogueVersionId,
        files: &Files,
    ) -> Result<(), Error> {
        if situation.folder.is_some() {
            situation.store.write_base(&Base {
                folder: folder::canonical(&self.inner.options.folder),
                id: id.clone(),
                files: own_files(files),
                merging: None,
            })?;
        }
        Ok(())
    }
}

/// Whether the active version is the restore that was asked for with
/// `expected`: made from it, with the content of the version before it.
fn was_restored(status: &CatalogueStatusResponse, expected: &CatalogueVersionId) -> bool {
    matches!(
        status.history.as_slice(),
        [.., previous, left, active]
            if left.id == *expected
                && active.base.as_ref() == Some(expected)
                && active.content_digest == previous.content_digest
    )
}

/// The base of `folder`. Another folder has none.
fn base_of(store: &StateStore, folder: &std::path::Path) -> Result<Option<Base>, Error> {
    let folder = folder::canonical(folder);
    Ok(store.base()?.filter(|base| base.folder == folder))
}

fn lacks_catalogue(overview: &Overview) -> bool {
    !overview.has_folder || (!overview.has_items && overview.base == BaseView::None)
}

fn require_folder(situation: &Situation) -> Result<&Collected, Error> {
    situation.folder.as_ref().ok_or_else(|| {
        Error::refused("there is no catalogue folder: create one or download the approved one")
    })
}

fn own_files(files: &Files) -> Files {
    own_items(files).into_values().flatten().collect()
}

fn record_consents(store: &StateStore, draft: &Draft, ids: &[ConsentId]) -> Result<(), Error> {
    let waiting: BTreeSet<&ConsentId> = draft
        .proposal
        .waiting
        .iter()
        .map(|waiting| &waiting.id)
        .collect();
    if !ids.iter().all(|id| waiting.contains(id)) {
        return Err(Error::Changed);
    }
    store.update(|state| state.consents.extend(ids.iter().map(|id| id.0.clone())))?;
    Ok(())
}

fn last_check_view(last: &LastCheckState) -> LastCheckView {
    LastCheckView {
        at: last.at,
        problems: last.problems.iter().map(Shown::text).collect(),
    }
}

fn check_stopped() -> Error {
    Error::refused("the check for new versions was stopped")
}

/// The prefix of each set that `files` registers, in file order.
fn registered_prefixes(files: &Files) -> Vec<String> {
    let entries = registrations(files).entries.into_iter();
    entries
        .map(|entry| entry.set.prefix)
        .filter(|prefix| set_prefix_problem(prefix).is_none())
        .collect()
}

/// `prefix` when the folder registers it without a problem: only such a set
/// can be checked alone.
fn registered_set(situation: &Situation, prefix: &str) -> Result<String, Error> {
    let read = registrations(&require_folder(situation)?.files);
    let entry = read.entries.iter().find(|entry| entry.set.prefix == prefix);
    let start = set_problem_start(prefix);
    match entry {
        None if read.is_unreadable() => Err(Error::Refused(
            read.problems
                .iter()
                .map(|problem| Shown::line(format!("catalog-sets.yaml: {problem}")))
                .collect(),
        )),
        None => Err(Error::refused(format!(
            "{start} is not in catalog-sets.yaml, so it cannot be checked"
        ))),
        Some(entry) if !entry.is_usable() => Err(Error::Refused(
            entry
                .problems
                .iter()
                .map(|problem| Shown::line(format!("{start}: {problem}")))
                .collect(),
        )),
        Some(_) => Ok(prefix.to_string()),
    }
}

/// What a check looks at: everything, or one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckScope {
    /// Every set, and the versions of the tools of every runtime.
    All,
    /// The versions of the tools of every runtime, and no set.
    Own,
    /// This set alone, and no version of a tool.
    Set(String),
}

/// A problem of a check with the prefix of its set; `None`: the own
/// catalogue, `catalog-sets.yaml` and the versions of the tools.
type SourceProblem = (Option<String>, String);

/// Fetches each registered set that has a consent, or only the set `only`.
/// Gives the problems in the order they were found.
fn fetch_sets(
    situation: &Situation,
    fetcher: Arc<dyn SetFetcher>,
    cancel: &CancelToken,
    only: Option<&str>,
) -> Result<Vec<SourceProblem>, Error> {
    let Some(folder) = &situation.folder else {
        return Ok(Vec::new());
    };
    let paths = &situation.store.paths;
    let sync = SetSync::new(paths.fetched_dir(), fetcher);
    // The job lock is held, so what is there is of a client that was killed.
    sync.store().sweep().map_err(Error::disk)?;
    let read = registrations(&folder.files);
    let mut problems: Vec<SourceProblem> = match only {
        Some(_) => Vec::new(),
        None => read
            .problems
            .iter()
            .map(|problem| (None, problem.clone()))
            .collect(),
    };
    if !read.has_problems() && only.is_none() {
        let registered: BTreeSet<&str> = read.usable().map(|set| set.prefix.as_str()).collect();
        for prefix in situation.state.fetched.keys() {
            if !registered.contains(prefix.as_str()) {
                sync.store().remove(prefix).map_err(Error::disk)?;
                situation.store.update(|state| {
                    state.fetched.remove(prefix);
                })?;
            }
        }
    }
    let chosen = read
        .usable()
        .filter(|set| only.is_none_or(|only| set.prefix == only));
    for set in chosen {
        if cancel.is_cancelled() {
            return Err(check_stopped());
        }
        let prefix = &set.prefix;
        let start = set_problem_start(prefix);
        if !situation.state.consents.contains(&registration_id(set).0) {
            problems.push((
                Some(prefix.clone()),
                format!("{start} was not fetched: its registration waits for your consent"),
            ));
            continue;
        }
        match sync.sync_one(set, Utc::now()) {
            Ok(()) => situation.store.update(|state| {
                state.fetched.insert(prefix.clone(), set.clone());
            })?,
            // Its problem is the stop, which says nothing about the set.
            Err(_) if cancel.is_cancelled() => return Err(check_stopped()),
            Err(found) => problems.extend(
                found
                    .iter()
                    .map(|problem| (Some(prefix.clone()), format!("{start}: {problem}"))),
            ),
        }
    }
    Ok(problems)
}

/// Looks for new versions of each runtime whose image stays. A runtime that
/// gets a new image takes the new versions in any case.
fn read_upstream(
    situation: &Situation,
    engine: &dyn ImageEngine,
    cancel: CancelToken,
    problems: &mut Vec<String>,
) -> Result<BTreeMap<RuntimeKey, UpstreamState>, Error> {
    let (Some(folder), Some(target)) = (&situation.folder, &situation.status.target) else {
        return Ok(BTreeMap::new());
    };
    let without_upstream = Selection::without_upstream();
    let draft = draft(situation, folder, &without_upstream)?;
    if draft.kept.is_empty() || !draft.proposal.problems.is_empty() {
        return Ok(BTreeMap::new());
    }
    let may_run: BTreeSet<String> = draft
        .scripts
        .iter()
        .filter(|(_, id)| situation.state.consents.contains(&id.0))
        .map(|(name, _)| name.clone())
        .collect();
    let scratch = situation.store.stage(&Files::new())?;
    let result = engine.upstream(&Work {
        instance: &situation.status.instance_id,
        catalogue: &draft.staged.dir,
        scratch: &scratch.dir,
        target,
        runtimes: draft.kept.clone(),
        may_run: may_run.clone(),
        registry_prefix: situation.state.registry_prefix.clone(),
        cancel,
        output: &|_| {},
    });
    let mut found = match result {
        Ok(found) => found,
        Err(EngineError::Cancelled) => return Err(check_stopped()),
        Err(EngineError::Failed(why)) => {
            problems.push(format!("no new versions could be read: {why}"));
            return Ok(BTreeMap::new());
        }
    };
    Ok(draft
        .kept
        .iter()
        .map(|work| {
            let key = work.definition.key.clone();
            let mut upstream = found.remove(&key).unwrap_or_default();
            let components = &work.definition.image.components;
            upstream.unread.extend(
                components
                    .iter()
                    .filter(|component| component.version.is_some())
                    .filter(|component| !may_run.contains(&component.name))
                    .map(|component| {
                        format!(
                            "the version of the component '{}' cannot be read: its script waits \
                             for your consent",
                            component.name
                        )
                    }),
            );
            let state = UpstreamState {
                definition_hash: definition_hash(&work.definition.image),
                compared_with: compared_with(work.approved.as_ref()),
                changes: upstream.changes,
                unread: upstream.unread,
            };
            (key, state)
        })
        .collect())
}

/// Merges the active version into the folder and records the new base.
fn bring(
    situation: &Situation,
    folder: &std::path::Path,
    mine: &Collected,
    base: Base,
) -> Result<MergeReport, Error> {
    // An entry that cannot be read would look like a deleted one.
    if !mine.problems.is_empty() {
        let reasons = mine.problems.iter();
        return Err(Error::Refused(
            reasons
                .map(|problem| Shown::line(problem.to_string()))
                .collect(),
        ));
    }
    let target = situation
        .status
        .active_id()
        .expect("the caller found an active version")
        .clone();
    let other = own_files(&situation.active_files());
    let plan = plan(&base.files, &mine.files, &other);
    folder::apply(folder, &plan.changes).map_err(Error::not_written)?;
    let files = merged_base(&base.files, &other, &plan.conflicts);
    let is_done = plan.conflicts.is_empty();
    situation.store.write_base(&Base {
        folder: folder::canonical(folder),
        id: if is_done { target.clone() } else { base.id },
        files,
        merging: (!is_done).then(|| Merging {
            target,
            files: other,
            open: plan.conflicts.clone(),
        }),
    })?;
    let paths = |changes: &[Change], removed: bool| -> Vec<Shown> {
        changes
            .iter()
            .filter(|change| change.after.is_none() == removed)
            .map(|change| Shown::line(&change.path))
            .collect()
    };
    Ok(MergeReport {
        written: paths(&plan.changes, false),
        removed: paths(&plan.changes, true),
        conflicts: plan.conflicts.iter().map(Shown::line).collect(),
    })
}

fn conflicts(situation: &Situation, folder: &Collected) -> Vec<Conflict> {
    let Some((base, merging)) = situation
        .base
        .as_ref()
        .and_then(|base| Some((base, base.merging.as_ref()?)))
    else {
        return Vec::new();
    };
    let sides = [&base.files, &folder.files, &merging.files].map(own_items);
    merging
        .open
        .iter()
        .map(|key| {
            let files = sides.each_ref().map(|side| side.get(key));
            let paths: BTreeSet<&String> = files
                .iter()
                .flatten()
                .flat_map(|files| files.keys())
                .collect();
            let text = |side: usize, path: &String| {
                files[side]
                    .and_then(|files| files.get(path))
                    .map(|file| Shown::bytes(&file.bytes.0))
            };
            Conflict {
                item: Shown::line(key),
                files: paths
                    .iter()
                    .map(|path| ConflictFile {
                        path: Shown::line(path),
                        base: text(0, path),
                        own: text(1, path),
                        other: text(2, path),
                    })
                    .collect(),
            }
        })
        .collect()
}

/// The files of a finished version.
fn unsent_files(unsent: &Unsent) -> Files {
    let CatalogueCommitRequest { content, files, .. } = &unsent.request;
    files
        .iter()
        .map(|(path, bytes)| {
            let executable = content.files.get(path).is_some_and(|file| file.executable);
            (path.clone(), FileEntry::new(bytes.0.clone(), executable))
        })
        .collect()
}

/// The finished version of the store, when it is still the one that was built
/// at `built_at`.
fn seen_unsent(store: &StateStore, built_at: DateTime<Utc>) -> Result<Unsent, Error> {
    store
        .unsent()?
        .filter(|unsent| unsent.built_at == built_at)
        .ok_or(Error::Changed)
}

/// What the `files` of the finished version mean, or why it cannot be sent
/// now.
fn unsent_facts(
    situation: &Situation,
    unsent: &Unsent,
    files: &Files,
) -> Result<Result<Facts, String>, Error> {
    let expected = &unsent.request.expected;
    if situation.status.active_id() != expected.as_ref() {
        return Ok(Err(match situation.status.active_id() {
            Some(active) => format!(
                "version {} is active now, and this one was approved against another version",
                active.number
            ),
            None => "the instance has no approved catalogue any more".to_string(),
        }));
    }
    let Some(target) = &situation.status.target else {
        return Ok(Err("no controller has reported to this instance".into()));
    };
    let staged = situation.store.stage(files)?;
    let facts = Facts::read(&staged.dir, files);
    let images = &unsent.request.content.images;
    let cannot_run = facts.runtimes.iter().any(|(key, definition)| {
        matches!(
            need(definition, images.get(key), target),
            Some(ImageNeed::Build(_))
        )
    });
    Ok(if cannot_run {
        Err("the controller of the instance cannot run its images".to_string())
    } else {
        Ok(facts)
    })
}

fn unsent_view(situation: &Situation, unsent: &Unsent) -> Result<UnsentView, Error> {
    let files = unsent_files(unsent);
    let (sources, refusal) = match unsent_facts(situation, unsent, &files)? {
        Ok(facts) => (situation.differences_of_version(&files, &facts), None),
        Err(reason) => (Vec::new(), Some(reason)),
    };
    Ok(UnsentView {
        built_at: unsent.built_at,
        base: unsent.request.expected.as_ref().map(|id| id.number),
        refusal: refusal.map(Shown::line),
        folder_differs: situation
            .folder
            .as_ref()
            .is_some_and(|folder| own_items(&folder.files) != own_items(&files)),
        sources,
    })
}

/// The id of the finished version `unsent`, when the history of the server has
/// it already: the answer of its send was lost.
fn id_in_history<'a>(
    status: &'a CatalogueStatusResponse,
    unsent: &Unsent,
) -> Option<&'a CatalogueVersionId> {
    let digest = content_digest(&unsent.request.content);
    status
        .history
        .iter()
        .find(|record| record.base == unsent.request.expected && record.content_digest == digest)
        .map(|record| &record.id)
}

/// Records that the version `id` has the content of `unsent`.
fn settle(store: &StateStore, unsent: &Unsent, id: &CatalogueVersionId) -> Result<(), Error> {
    let old = store.base()?.filter(|base| base.folder == unsent.folder);
    // Without the own folder in the version, a folder that was not in step
    // with the version before is not in step with this one either.
    let was_in_step = unsent.request.expected.is_none()
        || old.is_some_and(|base| {
            base.merging.is_none() && Some(&base.id) == unsent.request.expected.as_ref()
        });
    if unsent.has_own_folder || was_in_step {
        store.write_base(&Base {
            folder: unsent.folder.clone(),
            id: id.clone(),
            files: own_files(&unsent_files(unsent)),
            merging: None,
        })?;
    }
    Ok(store.remove_unsent()?)
}

fn failed(message: impl AsRef<str>, is_kept: bool) -> JobResult {
    JobResult::Failed {
        // The end of the output of a build has lines.
        message: Shown::text(message),
        problems: Vec::new(),
        is_kept,
    }
}

/// Sends a finished version, which is stored already.
async fn send(server: &dyn CatalogueServer, store: &StateStore, unsent: &Unsent) -> JobResult {
    let answer = match server.commit(&unsent.request).await {
        Ok(answer) => answer,
        Err(CatalogueWriteError::Refused(refusal)) => {
            // The same content is refused again; another reason can pass.
            let is_final =
                [CATALOGUE_INVALID_CODE, CATALOGUE_TOO_LARGE_CODE].contains(&refusal.code.as_str());
            let is_kept = !(is_final && store.remove_unsent().is_ok());
            return JobResult::Failed {
                message: Shown::line(refusal.message),
                problems: refusal
                    .problems
                    .into_iter()
                    .map(ProblemView::from)
                    .collect(),
                is_kept,
            };
        }
        Err(CatalogueWriteError::Client(error)) => return failed(error.to_string(), true),
    };
    if answer.version.content_digest != content_digest(&unsent.request.content) {
        return failed(
            "the server answered for another content than the one sent",
            true,
        );
    }
    if let Err(error) = settle(store, unsent, &answer.version.id) {
        // The next refresh finds the version in the history and records it.
        tracing::warn!("cannot record the approved version: {error}");
    }
    if answer.is_active() {
        JobResult::Approved {
            version: answer.version.id,
        }
    } else {
        JobResult::Superseded {
            version: answer.version.id,
            active: answer.active,
        }
    }
}

/// A confirmed approval.
struct Approval {
    situation: Situation,
    folder: PathBuf,
    has_own_folder: bool,
    engine: Arc<dyn ImageEngine>,
    server: Arc<dyn CatalogueServer>,
    job: Arc<Job>,
}

impl Approval {
    async fn run(&self, draft: Draft) -> JobResult {
        let digest = draft.proposal.digest.clone();
        let mut content = draft.content.clone();
        let (staged, files) = match self.build(draft, &mut content).await {
            Ok(built) => built,
            Err(result) => return result,
        };
        // A script of the owner's own user could have changed the directory
        // that was built from. Then the images are not those of the content.
        let present = content_of(&staged.dir).map(|content| content_digest(&content));
        if present.ok().as_ref() != Some(&digest) {
            return failed("the staged catalogue changed during the build", false);
        }
        drop(staged);
        if !self.job.cancel.seal() {
            return JobResult::Cancelled;
        }
        self.job.sending();
        let unsent = Unsent {
            built_at: Utc::now(),
            request: CatalogueCommitRequest {
                expected: self.situation.status.active_id().cloned(),
                content,
                files: files
                    .into_iter()
                    .map(|(path, file)| (path, CatalogueFileBytes(file.bytes.0.to_vec())))
                    .collect(),
            },
            folder: self.folder.clone(),
            has_own_folder: self.has_own_folder,
        };
        // First on the disk: after a lost answer or a crash it can be sent
        // again without a build.
        if let Err(error) = self.situation.store.write_unsent(&unsent) {
            return failed(error.to_string(), false);
        }
        send(self.server.as_ref(), &self.situation.store, &unsent).await
    }

    /// Builds the images that are needed and adds their records to `content`.
    async fn build(
        &self,
        draft: Draft,
        content: &mut CatalogueContent,
    ) -> Result<(crate::state::Staged, Files), JobResult> {
        let Draft {
            staged,
            files,
            builds,
            build_scripts,
            ..
        } = draft;
        let (Some(target), false) = (&self.situation.status.target, builds.is_empty()) else {
            return Ok((staged, files));
        };
        let (engine, job) = (self.engine.clone(), self.job.clone());
        let instance = self.situation.status.instance_id.clone();
        let registry_prefix = self.situation.state.registry_prefix.clone();
        let (thread_target, runtimes) = (target.clone(), builds.clone());
        let scratch = match self.situation.store.stage(&Files::new()) {
            Ok(scratch) => scratch,
            Err(error) => return Err(failed(error.to_string(), false)),
        };
        let built = tokio::task::spawn_blocking(move || {
            let result = engine.build(&Work {
                instance: &instance,
                catalogue: &staged.dir,
                scratch: &scratch.dir,
                target: &thread_target,
                runtimes,
                may_run: build_scripts,
                registry_prefix,
                cancel: job.cancel.clone(),
                output: &|line| job.print(line),
            });
            (result, staged)
        })
        .await;
        let (built, staged) = match built {
            Ok((Ok(built), staged)) => (built, staged),
            Ok((Err(EngineError::Cancelled), _)) => return Err(JobResult::Cancelled),
            Ok((Err(EngineError::Failed(why)), _)) => return Err(failed(why, false)),
            Err(_) => return Err(failed("the image build stopped unexpectedly", false)),
        };
        for RuntimeWork { definition, .. } in &builds {
            let key = &definition.key;
            let Some(record) = built.images.get(key) else {
                return Err(failed(format!("the build made no image for {key}"), false));
            };
            if let Some(problem) = record_problem(definition, record, target) {
                return Err(failed(format!("{key}: {problem}"), false));
            }
            content.images.insert(key.clone(), record.clone());
        }
        if let Some(prefix) = built.registry_prefix {
            let store = &self.situation.store;
            if let Err(error) = store.update(|state| state.registry_prefix = Some(prefix)) {
                return Err(failed(error.to_string(), false));
            }
        }
        Ok((staged, files))
    }
}

/// Whether an automatic check is due at `now`: never with the interval
/// `None` (off), always before the first check, and once `interval` has
/// passed since `last_check`. A last check in the future (the clock went
/// back) is due too, so a wrong clock cannot stop the checks.
fn is_due(
    now: DateTime<Utc>,
    last_check: Option<DateTime<Utc>>,
    interval: Option<Duration>,
) -> bool {
    let Some(interval) = interval else {
        return false;
    };
    let Some(last_check) = last_check else {
        return true;
    };
    match (now - last_check).to_std() {
        Ok(elapsed) => elapsed >= interval,
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_automatic_check_is_due_once_per_interval() {
        let time = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
        let last = time("2026-12-18T08:00:00Z");
        let day = Some(Duration::from_secs(24 * 3600));
        for (now, last, interval, due) in [
            ("2026-12-19T08:00:01Z", Some(last), day, true),
            ("2026-12-18T10:00:00Z", Some(last), day, false),
            ("2026-12-18T10:00:00Z", None, day, true),
            ("2027-12-19T08:00:00Z", Some(last), None, false),
            ("2026-12-17T08:00:00Z", Some(last), day, true),
        ] {
            assert_eq!(
                is_due(time(now), last, interval),
                due,
                "{now} {last:?} {interval:?}"
            );
        }
    }
}
