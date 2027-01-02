//! The approval of the catalogue in a local `narsor-web`: the routes that the
//! browser uses, and the periodic check. Every step is one of
//! [`CatalogueClient`], as in `narsor-cli` and the TUI, and the answers are
//! its views.
//!
//! # When it is there
//!
//! | `web.token` | `web.image_check` | routes | periodic check |
//! |---|---|---|---|
//! | `server` | `true` | present | yes |
//! | `server` | `false` | present | no |
//! | `passthrough` | any | absent (`404`) | no |
//!
//! These routes run git and scripts with the access of the user of this
//! process. In the `passthrough` mode that is the computer of the web server,
//! not the one of the person at the browser, so nothing of this exists there.
//!
//! # Routes
//!
//! All below `/gateway/v1/catalog`.
//!
//! | route | what it does |
//! |---|---|
//! | `GET  ` | the [`Overview`]; `?without=own,team` leaves parts out, `?only=team` takes one source alone |
//! | `GET  /status` | `{is_checking}`: whether this process checks now, for a page that waits |
//! | `GET  /job` | the running approval or the last one; `null`: none |
//! | `GET  /note` | what a new task must say about the folder; `null`: nothing |
//! | `GET  /branches?repository=team/app` | the branches of a repository of a set |
//! | `POST /address` | accepts the address `{known, now}` |
//! | `POST /check` | a check now, answered when it ends; `?source=own` or `?source=team` checks one source |
//! | `POST /consents` | agrees to `{without or only, consents}` |
//! | `POST /skip` | hides the new versions `{proposal, without, choice}` |
//! | `POST /approve` | starts the approval `{proposal, without or only, consents}` (`202`) |
//! | `POST /cancel` | stops it, until it is being sent |
//! | `POST /unsent/send`, `/unsent/discard` | for the version `{built_at}` |
//! | `POST /merge`, `/download`, `/example` | writes into the folder |
//! | `POST /resolve` | closes the conflict of `{item}` |
//! | `GET  /restore`, `POST /restore` | what it changes; restores over `{expected}` |
//! | `POST /repositories`, `DELETE /repositories/{id}` | edits the folder |
//! | `POST /sets/open` | the form of a new set, or of the set `{prefix}`, with the stamp of `catalog-sets.yaml` |
//! | `POST /sets/read` | `{form, is_new}`: the fetch that waits for the consent, or the slots and the secrets of the set file, each secret with whether it has a value |
//! | `POST /sets/consent` | the consent `{form, consent}` for that fetch: the one of a check |
//! | `POST /sets/save` | `{form, is_new, stamp}`: writes the entry of that set into `catalog-sets.yaml` |
//! | `PUT  /secrets/{runtime}/{name}` | `{value}`: gives the secret of a set to the instance, as `narsor-cli secret set` does |
//!
//! They need the session token, behind the `Host`/`Origin` guard of
//! [`crate::gateway`]. A request names what the page showed: an approval the
//! id of the proposal and each consent, so an old page starts nothing. No
//! request means "everything that waits". No path, URL or command of the
//! computer comes from a request, except the address of a repository, which
//! is only written to the folder, and the set editor: its address is fetched
//! with the owner's git access only after the consent of a check, and the
//! local paths of its slots are checked by the rule of the approval and
//! written only to `catalog-sets.yaml`. The value of a secret goes to the
//! instance and nowhere else: it is in no file, no log and no answer.
//!
//! # A page that closes
//!
//! An action goes on when its request ends, and the next page sees it. A
//! check of this process never asks: a web server has no terminal. What git
//! needs an answer for is a problem of the check, and the page names the
//! command that can ask (`narsor-cli catalog check`).

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::Extension;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use narsor_api_client::api::{CatalogueWriteError, ClientError};
use narsor_catalog_client::{
    CatalogueClient, CatalogueServer, CheckScope, Choice, ConsentId, Error, ExampleReport,
    FolderNote, JobView, LastCheckView, MergeReport, NewAddress, NewRepository, OpenedSet,
    Overview, Prompts, ProposalId, RepositoryChange, RestorePreview, SavedSet, Selection, SetForm,
    SetPreview, SetRead, SetStamp, Shown, Waiting,
};
use narsor_protocol::controller::{
    CatalogueCommitRequest, CatalogueCommitResponse, CatalogueStatusResponse, CatalogueVersionId,
    CatalogueVersionResponse, SecretChangeView, SecretRuntime, SetSecretRequest,
    MAX_SECRET_VALUE_BYTES,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::gateway::{Gateway, Upstream};

/// How often the loop looks whether a check is due
/// (`client.image.check_interval`).
const CHECK_TICK: Duration = Duration::from_secs(15 * 60);

/// The largest request body: ids and names, never a file.
const BODY_LIMIT: usize = 64 * 1024;

/// The largest body of the route of a secret: the value, and the JSON around
/// it.
const SECRET_BODY_LIMIT: usize = MAX_SECRET_VALUE_BYTES + 4 * 1024;

/// A local daemon can restart on another port, so each call goes through
/// [`Upstream::call`]. A repeated write is safe: the server answers it with
/// the version it has.
impl CatalogueServer for Upstream {
    fn status(&self) -> BoxFuture<'_, Result<CatalogueStatusResponse, ClientError>> {
        Box::pin(self.call(|client| async move { client.catalogue_status().await }))
    }

    fn version(&self, number: u64) -> BoxFuture<'_, Result<CatalogueVersionResponse, ClientError>> {
        Box::pin(self.call(move |client| async move { client.catalogue_version(number).await }))
    }

    fn commit<'a>(
        &'a self,
        request: &'a CatalogueCommitRequest,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        Box::pin(async move {
            self.call(|client| async move { answered(client.commit_catalogue(request).await) })
                .await?
        })
    }

    fn restore<'a>(
        &'a self,
        expected: &'a CatalogueVersionId,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        Box::pin(async move {
            self.call(|client| async move { answered(client.restore_catalogue(expected).await) })
                .await?
        })
    }
}

/// A refusal is an answer of the server: only a call without one is made
/// again.
fn answered<T>(
    result: Result<T, CatalogueWriteError>,
) -> Result<Result<T, CatalogueWriteError>, ClientError> {
    match result {
        Err(CatalogueWriteError::Client(error)) => Err(error),
        answer => Ok(answer),
    }
}

/// The approval flow of this process.
#[derive(Clone)]
pub struct CatalogueService {
    client: CatalogueClient,
    /// How many checks run now.
    checks: Arc<AtomicUsize>,
    /// Each action holds it for reading, and the end of the process for
    /// writing: nothing starts after [`Self::shutdown`].
    actions: Arc<RwLock<()>>,
}

impl CatalogueService {
    pub fn new(client: CatalogueClient) -> Self {
        Self {
            client,
            checks: Arc::default(),
            actions: Arc::default(),
        }
    }

    /// Runs `work` to its end, also when the request that asked for it is
    /// gone.
    async fn act<T, F, Fut>(&self, work: F) -> Result<T, Refusal>
    where
        T: Send + 'static,
        F: FnOnce(CatalogueClient) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let service = self.clone();
        let running = tokio::spawn(async move {
            let _action = service.actions.read().await;
            work(service.client.clone()).await
        });
        running
            .await
            .map_err(|_| Refusal::Broken)?
            .map_err(Refusal::from)
    }

    fn is_checking(&self) -> bool {
        self.checks.load(Ordering::Relaxed) > 0
    }

    /// Checks at start and then every [`CHECK_TICK`], when the last check of
    /// any client on this computer is older than `interval`.
    pub fn spawn_checks(&self, interval: Duration) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                let checks = Counted::new(&service.checks);
                let checked = service
                    .act(move |client| async move { client.check_if_due(Some(interval)).await })
                    .await;
                drop(checks);
                if let Err(refusal) = checked {
                    tracing::warn!("narsor-web: the check of the catalogue failed: {refusal}");
                }
                tokio::time::sleep(CHECK_TICK).await;
            }
        });
    }

    /// Stops the approval and the check with their git and scripts, and lets
    /// nothing start again. Call it before the process ends.
    pub async fn shutdown(&self) {
        // From here on a new action waits. Those that run are stopped until
        // none is left: one of them can start its work after a stop.
        let closed = self.actions.write();
        tokio::pin!(closed);
        let closed = loop {
            tokio::select! {
                biased;
                closed = &mut closed => break closed,
                () = async {
                    self.client.shutdown().await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                } => {}
            }
        };
        std::mem::forget(closed);
        // The approval that the last action started.
        self.client.shutdown().await;
    }
}

/// Counts for as long as it lives.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(count))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Why a request did nothing, for the browser.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0}")]
    Client(#[from] Error),
    /// The request does not say what to do.
    #[error("{0}")]
    Request(String),
    #[error("the action ended with a fault of narsor-web")]
    Broken,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            Self::Client(Error::Busy) => (StatusCode::CONFLICT, "catalog_busy"),
            Self::Client(Error::NewAddress { .. }) => (StatusCode::CONFLICT, "catalog_new_address"),
            Self::Client(Error::Changed) => (StatusCode::CONFLICT, "catalog_changed"),
            Self::Client(Error::Refused(_) | Error::RepositoryId(_)) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "catalog_refused")
            }
            Self::Client(Error::Fields(_)) => (StatusCode::UNPROCESSABLE_ENTITY, "catalog_fields"),
            Self::Client(Error::Server(_)) => (StatusCode::BAD_GATEWAY, "catalog_server"),
            Self::Client(Error::Disk(_)) => (StatusCode::INTERNAL_SERVER_ERROR, "catalog_disk"),
            Self::Request(_) => (StatusCode::BAD_REQUEST, "catalog_request"),
            Self::Broken => (StatusCode::INTERNAL_SERVER_ERROR, "catalog_broken"),
        };
        let mut body = serde_json::json!({ "code": code, "message": self.to_string() });
        // A form shows each problem at its field.
        if let Self::Client(Error::Fields(problems)) = &self {
            body["fields"] = serde_json::json!(problems);
        }
        (status, Json(body)).into_response()
    }
}

type Answer<T> = Result<Json<T>, Refusal>;
type Service = State<CatalogueService>;

/// The routes of the browser, behind the session token.
pub(crate) fn routes(service: CatalogueService, gateway: Arc<Gateway>) -> Router<Arc<Gateway>> {
    let routes = Router::new()
        .route("/", get(overview))
        .route("/status", get(status))
        .route("/job", get(job))
        .route("/note", get(note))
        .route("/branches", get(branches))
        .route("/address", post(accept_address))
        .route("/check", post(check))
        .route("/consents", post(agree))
        .route("/skip", post(skip))
        .route("/approve", post(approve))
        .route("/cancel", post(cancel))
        .route("/unsent/send", post(send_unsent))
        .route("/unsent/discard", post(discard_unsent))
        .route("/merge", post(merge))
        .route("/download", post(download))
        .route("/example", post(example))
        .route("/resolve", post(resolve))
        .route("/restore", get(restore_preview).post(restore))
        .route("/repositories", post(add_repository))
        .route("/repositories/{id}", delete(remove_repository))
        .route("/sets/open", post(open_set))
        .route("/sets/read", post(read_set))
        .route("/sets/consent", post(agree_fetch))
        .route("/sets/save", post(save_set))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        // A value is larger than the other bodies, and only this route takes it.
        .merge(
            Router::new()
                .route("/secrets/{runtime}/{name}", put(put_secret))
                .layer(DefaultBodyLimit::max(SECRET_BODY_LIMIT)),
        )
        .layer(Extension(Arc::clone(&gateway)))
        // The last layer runs first: without the token no body is read.
        .route_layer(middleware::from_fn_with_state(gateway, session))
        .with_state(service);
    Router::new().nest("/gateway/v1/catalog", routes)
}

async fn session(State(gateway): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    if !gateway.session_matches(request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

/// The parts that the page left out, each as a [`Choice`] writes itself.
fn selection(without: &[String]) -> Result<Selection, Refusal> {
    let choices: Result<Vec<Choice>, String> = without.iter().map(|text| text.parse()).collect();
    choices.map(Selection::without).map_err(Refusal::Request)
}

/// The own catalogue or a set, which `text` names as a [`Choice`] writes
/// itself.
fn source(text: &str) -> Result<Choice, Refusal> {
    match text.parse().map_err(Refusal::Request)? {
        Choice::Upstream(_) => Err(Refusal::Request(
            "name the own catalogue with 'own' or a catalog set with its prefix".to_string(),
        )),
        choice => Ok(choice),
    }
}

/// The selection of a page: one source alone, or everything except
/// `without`.
fn limited(only: Option<&str>, without: &[String]) -> Result<Selection, Refusal> {
    match only {
        None => selection(without),
        Some(_) if !without.is_empty() => Err(Refusal::Request(
            "'only' and 'without' cannot be used together".to_string(),
        )),
        Some(only) => Ok(Selection::only(&source(only)?)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverviewQuery {
    #[serde(default)]
    without: String,
    only: Option<String>,
}

/// [`Overview`], and whether this process checks for new versions now.
#[derive(Serialize)]
struct OverviewView {
    #[serde(flatten)]
    overview: Overview,
    is_checking: bool,
}

async fn overview(
    State(service): Service,
    query: Result<Query<OverviewQuery>, QueryRejection>,
) -> Answer<OverviewView> {
    let Query(query) = query.map_err(|error| Refusal::Request(error.body_text()))?;
    let without: Vec<String> = query
        .without
        .split(',')
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .collect();
    let selection = limited(query.only.as_deref(), &without)?;
    let overview = service.client.refresh(&selection).await?;
    Ok(Json(OverviewView {
        overview,
        is_checking: service.is_checking(),
    }))
}

/// What a page asks for again and again while a check runs: it reads neither
/// the folder nor the server.
#[derive(Serialize)]
struct Status {
    is_checking: bool,
}

async fn status(State(service): Service) -> Json<Status> {
    Json(Status {
        is_checking: service.is_checking(),
    })
}

async fn job(State(service): Service) -> Json<Option<JobView>> {
    Json(service.client.job())
}

async fn note(State(service): Service) -> Answer<Option<FolderNote>> {
    Ok(Json(service.client.folder_note().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchesQuery {
    repository: String,
}

/// The same shape as the answer of the server for an own repository.
#[derive(Serialize)]
struct Branches {
    branches: Vec<Shown>,
}

async fn branches(
    State(service): Service,
    query: Result<Query<BranchesQuery>, QueryRejection>,
) -> Answer<Branches> {
    let Query(query) = query.map_err(|error| Refusal::Request(error.body_text()))?;
    let branches = service
        .act(|client| async move { client.branches(&query.repository).await })
        .await?;
    Ok(Json(Branches { branches }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Addresses {
    known: String,
    now: String,
}

async fn accept_address(
    State(service): Service,
    Json(shown): Json<Addresses>,
) -> Result<StatusCode, Refusal> {
    service
        .act(|client| async move {
            let seen = NewAddress {
                known: Shown::line(shown.known),
                now: Shown::line(shown.now),
            };
            client.accept_address(&seen).await
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckQuery {
    /// `None`: everything.
    source: Option<String>,
}

async fn check(
    State(service): Service,
    query: Result<Query<CheckQuery>, QueryRejection>,
) -> Answer<LastCheckView> {
    let Query(query) = query.map_err(|error| Refusal::Request(error.body_text()))?;
    let scope = match query.source.as_deref().map(source).transpose()? {
        None => CheckScope::All,
        Some(Choice::Set(prefix)) => CheckScope::Set(prefix),
        Some(_) => CheckScope::Own,
    };
    let checks = Counted::new(&service.checks);
    let checked = service
        .act(|client| async move {
            let _checks = checks;
            client.check_scope(scope, Prompts::Never).await
        })
        .await?;
    Ok(Json(checked))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Consents {
    #[serde(default)]
    without: Vec<String>,
    only: Option<String>,
    consents: Vec<ConsentId>,
}

async fn agree(
    State(service): Service,
    Json(shown): Json<Consents>,
) -> Result<StatusCode, Refusal> {
    let selection = limited(shown.only.as_deref(), &shown.without)?;
    service
        .act(|client| async move { client.agree(&selection, &shown.consents).await })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Skip {
    proposal: ProposalId,
    without: Vec<String>,
    /// The runtime, as the choice of its new versions.
    choice: String,
}

async fn skip(State(service): Service, Json(shown): Json<Skip>) -> Result<StatusCode, Refusal> {
    let selection = selection(&shown.without)?;
    let Ok(Choice::Upstream(runtime)) = shown.choice.parse() else {
        return Err(Refusal::Request(
            "only the new versions of a runtime can be skipped".to_string(),
        ));
    };
    service
        .act(move |client| async move {
            client
                .skip_upstream(&shown.proposal, &selection, &[runtime])
                .await
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    proposal: ProposalId,
    #[serde(default)]
    without: Vec<String>,
    only: Option<String>,
    consents: Vec<ConsentId>,
}

async fn approve(
    State(service): Service,
    Json(shown): Json<Approval>,
) -> Result<StatusCode, Refusal> {
    let selection = limited(shown.only.as_deref(), &shown.without)?;
    service
        .act(|client| async move {
            client
                .approve(&shown.proposal, &selection, &shown.consents)
                .await
        })
        .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize)]
struct Cancelled {
    /// `false`: nothing runs, or the version is being sent already.
    is_cancelled: bool,
}

async fn cancel(State(service): Service) -> Json<Cancelled> {
    Json(Cancelled {
        is_cancelled: service.client.cancel(),
    })
}

/// Names the version that was built and not sent.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unsent {
    built_at: DateTime<Utc>,
}

async fn send_unsent(
    State(service): Service,
    Json(shown): Json<Unsent>,
) -> Result<StatusCode, Refusal> {
    service
        .act(move |client| async move { client.send_unsent(shown.built_at).await })
        .await?;
    Ok(StatusCode::ACCEPTED)
}

async fn discard_unsent(
    State(service): Service,
    Json(shown): Json<Unsent>,
) -> Result<StatusCode, Refusal> {
    service
        .act(move |client| async move { client.discard_unsent(shown.built_at).await })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn merge(State(service): Service) -> Answer<MergeReport> {
    let report = service.act(|client| async move { client.merge().await });
    Ok(Json(report.await?))
}

async fn download(State(service): Service) -> Answer<MergeReport> {
    let report = service.act(|client| async move { client.download().await });
    Ok(Json(report.await?))
}

/// Runs an edit of the folder, which blocks for as long as a file takes.
async fn edit<T: Send + 'static>(
    service: &CatalogueService,
    work: impl FnOnce(narsor_catalog_client::OwnerFolder) -> Result<T, Error> + Send + 'static,
) -> Answer<T> {
    let folder = service.client.owner_folder();
    let done = tokio::task::spawn_blocking(move || work(folder)).await;
    Ok(Json(done.map_err(|_| Refusal::Broken)??))
}

async fn example(State(service): Service) -> Answer<ExampleReport> {
    edit(&service, |folder| folder.create_example()).await
}

async fn add_repository(
    State(service): Service,
    Json(repository): Json<NewRepository>,
) -> Answer<RepositoryChange> {
    edit(&service, |folder| folder.add_repository(repository)).await
}

async fn remove_repository(
    State(service): Service,
    Path(id): Path<String>,
) -> Answer<RepositoryChange> {
    edit(&service, move |folder| folder.remove_repository(&id)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolved {
    item: String,
}

async fn resolve(
    State(service): Service,
    Json(resolved): Json<Resolved>,
) -> Result<StatusCode, Refusal> {
    service
        .act(|client| async move { client.resolve(&resolved.item).await })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restore_preview(State(service): Service) -> Answer<RestorePreview> {
    Ok(Json(service.client.restore_preview().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    expected: CatalogueVersionId,
}

async fn restore(
    State(service): Service,
    Json(shown): Json<Restore>,
) -> Answer<CatalogueVersionId> {
    let restored = service.act(|client| async move { client.restore(&shown.expected).await });
    Ok(Json(restored.await?))
}

// ---------------------------------------------------------------------
// The set editor
// ---------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenSet {
    /// `None`: a new set.
    prefix: Option<String>,
}

async fn open_set(State(service): Service, Json(open): Json<OpenSet>) -> Answer<OpenedSet> {
    let opened = service
        .act(move |client| async move { client.open_set(open.prefix.as_deref()).await })
        .await?;
    Ok(Json(opened))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FormRequest {
    form: SetForm,
    is_new: bool,
}

/// What a read of the set file gives: the fetch that waits for the consent,
/// or what the set file declares.
#[derive(Serialize)]
#[serde(untagged)]
enum ReadAnswer {
    Waiting { waiting: Waiting },
    Read(SetPreview),
}

async fn read_set(
    State(service): Service,
    Extension(gateway): Extension<Arc<Gateway>>,
    Json(request): Json<FormRequest>,
) -> Answer<ReadAnswer> {
    let read = service
        .act(move |client| async move {
            // A web server has no terminal: it never asks.
            client
                .read_set(&request.form, request.is_new, Prompts::Never)
                .await
        })
        .await?;
    Ok(Json(match read {
        SetRead::Waiting(waiting) => ReadAnswer::Waiting { waiting },
        SetRead::Read(preview) => {
            // Names only: a value never leaves the stores of the instance.
            let view = gateway
                .upstream()
                .call(|client| async move { client.control_secrets().await })
                .await;
            ReadAnswer::Read(match view {
                Ok(view) => preview.with_state(&view),
                Err(_) => preview,
            })
        }
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchConsent {
    form: SetForm,
    consent: ConsentId,
}

async fn agree_fetch(
    State(service): Service,
    Json(request): Json<FetchConsent>,
) -> Result<StatusCode, Refusal> {
    service
        .act(move |client| async move { client.agree_fetch(&request.form, &request.consent).await })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    form: SetForm,
    is_new: bool,
    stamp: SetStamp,
}

async fn save_set(State(service): Service, Json(request): Json<SaveRequest>) -> Answer<SavedSet> {
    let saved = service
        .act(move |client| async move {
            client
                .save_set(&request.form, request.is_new, &request.stamp)
                .await
        })
        .await?;
    Ok(Json(saved))
}

/// Gives a value to the instance with the route that `narsor-cli secret set`
/// uses. The value is in no log and no answer; a refusal of the store is the
/// text of the server, which names the `kubectl` command and never a value.
async fn put_secret(
    Extension(gateway): Extension<Arc<Gateway>>,
    Path((runtime, name)): Path<(String, String)>,
    Json(request): Json<SetSecretRequest>,
) -> Result<Json<SecretChangeView>, Response> {
    let Some(runtime) = SecretRuntime::parse(&runtime) else {
        return Err(
            Refusal::Request("the runtime is 'runner' or 'automation'".into()).into_response(),
        );
    };
    let value = request.value;
    let stored = gateway
        .upstream()
        .call(|client| {
            let (name, value) = (name.clone(), value.clone());
            async move { client.control_set_secret(runtime, &name, &value).await }
        })
        .await;
    stored.map(Json).map_err(|error| match error {
        ClientError::Refused { code, message } => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "code": code, "message": message })),
        )
            .into_response(),
        error => Refusal::Client(Error::Server(Shown::line(error.to_string()))).into_response(),
    })
}
