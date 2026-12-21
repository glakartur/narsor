//! Integration tests of `narsor-cli catalog-set …`: the commands run
//! through [`operate`] on the [`CatalogSetApi`] seam with a scripted double
//! of the owner's routes, and a [`PollClock`] that moves only when the
//! command pauses, so the waiting `update` runs without sleeping. The
//! `forget-host-key` command runs against a real server.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use clap::Parser;
use futures::future::BoxFuture;
use narsor::api::ClientError;
use narsor::cli::catalog_set::{operate, CatalogSetApi, CatalogSetCommand, PollClock};
use narsor::cli::{Cli, Command};
use narsor_protocol::controller::{
    CatalogSetForgetHostKeyResponse, CatalogSetListResponse, CatalogSetView,
};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const NEW_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

fn start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap()
}

/// A clock that moves forward by each pause.
struct PausedClock(Mutex<DateTime<Utc>>);

impl PausedClock {
    fn new() -> Self {
        Self::at(start())
    }

    fn at(time: DateTime<Utc>) -> Self {
        Self(Mutex::new(time))
    }
}

impl PollClock for PausedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }

    fn pause(&self, duration: Duration) -> BoxFuture<'_, ()> {
        *self.0.lock().unwrap() += chrono::Duration::from_std(duration).unwrap();
        Box::pin(async {})
    }
}

/// The owner's routes: the update answers `posted`; each read answers the
/// next scripted list, the last one again when the script runs out.
struct ScriptedApi {
    posted: Result<CatalogSetListResponse, ClientError>,
    reads: Mutex<VecDeque<CatalogSetListResponse>>,
    requests: Mutex<Vec<Option<String>>>,
    read_count: Mutex<usize>,
    checks: Mutex<usize>,
}

impl ScriptedApi {
    fn new(posted: CatalogSetListResponse, reads: Vec<CatalogSetListResponse>) -> Self {
        Self::answering(Ok(posted), reads)
    }

    fn answering(
        posted: Result<CatalogSetListResponse, ClientError>,
        reads: Vec<CatalogSetListResponse>,
    ) -> Self {
        Self {
            posted,
            reads: Mutex::new(reads.into()),
            requests: Mutex::new(Vec::new()),
            read_count: Mutex::new(0),
            checks: Mutex::new(0),
        }
    }
}

impl CatalogSetApi for ScriptedApi {
    fn catalog_sets(&self) -> BoxFuture<'_, Result<CatalogSetListResponse, ClientError>> {
        *self.read_count.lock().unwrap() += 1;
        let mut reads = self.reads.lock().unwrap();
        let answer = if reads.len() > 1 {
            reads.pop_front().unwrap()
        } else {
            reads.front().cloned().unwrap_or_default()
        };
        Box::pin(async move { Ok(answer) })
    }

    fn update_catalog_sets<'a>(
        &'a self,
        prefix: Option<&'a str>,
    ) -> BoxFuture<'a, Result<CatalogSetListResponse, ClientError>> {
        self.requests
            .lock()
            .unwrap()
            .push(prefix.map(str::to_string));
        let answer = match &self.posted {
            Ok(list) => Ok(list.clone()),
            Err(ClientError::NotFound) => Err(ClientError::NotFound),
            Err(other) => panic!("unscripted error {other:?}"),
        };
        Box::pin(async move { answer })
    }

    fn check_catalog_sets(&self) -> BoxFuture<'_, Result<CatalogSetListResponse, ClientError>> {
        *self.checks.lock().unwrap() += 1;
        let answer = self.posted.as_ref().cloned().unwrap_or_default();
        Box::pin(async move { Ok(answer) })
    }

    fn forget_host_key<'a>(
        &'a self,
        _host: &'a str,
    ) -> BoxFuture<'a, Result<CatalogSetForgetHostKeyResponse, ClientError>> {
        panic!("not scripted: the forget test uses a real server")
    }
}

/// The set `team` with a copy at [`COMMIT`], updated an hour before the
/// start.
fn team() -> CatalogSetView {
    CatalogSetView {
        prefix: "team".to_string(),
        name: Some("Team workflows".to_string()),
        description: Some("The workflows of the team".to_string()),
        url: "https://git.example/team/sets.git".to_string(),
        git_ref: Some("main".to_string()),
        commit: Some(COMMIT.to_string()),
        updated_at: Some(start() - chrono::Duration::hours(1)),
        last_attempt_at: Some(start() - chrono::Duration::hours(1)),
        next_attempt_at: Some(start() + chrono::Duration::minutes(5)),
        requested: false,
        updating: false,
        problems: Vec::new(),
    }
}

fn list(sets: Vec<CatalogSetView>) -> CatalogSetListResponse {
    CatalogSetListResponse {
        sets,
        problems: Vec::new(),
    }
}

fn command(args: &[&str]) -> CatalogSetCommand {
    let mut line = vec!["narsor-cli", "catalog-set"];
    line.extend_from_slice(args);
    match Cli::try_parse_from(line).unwrap().command {
        Command::CatalogSet { command } => command,
        other => panic!("not a catalog-set command: {other:?}"),
    }
}

#[tokio::test]
async fn the_list_names_each_set_with_its_commit_last_update_and_problems() {
    let broken = CatalogSetView {
        problems: vec!["the fetch failed: repository not found".to_string()],
        ..team()
    };
    let never = CatalogSetView {
        prefix: "ops".to_string(),
        name: None,
        description: None,
        git_ref: None,
        commit: None,
        updated_at: None,
        last_attempt_at: None,
        next_attempt_at: None,
        ..team()
    };
    let listing = CatalogSetListResponse {
        sets: vec![broken, never],
        problems: vec!["catalog-sets.yaml: line 3: unknown field `branch`".to_string()],
    };
    let api = ScriptedApi::new(list(Vec::new()), vec![listing]);

    let outcome = operate(&api, command(&["list"]), &PausedClock::new())
        .await
        .unwrap();

    let text = outcome.output;
    assert!(text.contains("team\n  name: Team workflows"), "{text}");
    assert!(
        text.contains("url: https://git.example/team/sets.git"),
        "{text}"
    );
    assert!(text.contains("ref: main"), "{text}");
    assert!(text.contains("commit: 0123456789ab\n"), "{text}");
    assert!(!text.contains(COMMIT), "the commit is shortened: {text}");
    assert!(text.contains("last update: 1h ago"), "{text}");
    assert!(text.contains("next attempt: in 5m"), "{text}");
    assert!(
        text.contains("problem: the fetch failed: repository not found"),
        "{text}"
    );
    assert!(
        text.contains("ops\n  url:") && text.contains("ref: the default branch"),
        "{text}"
    );
    assert!(text.contains("last update: never updated"), "{text}");
    assert!(
        text.contains("Problems of catalog-sets.yaml:\n  catalog-sets.yaml: line 3"),
        "{text}"
    );
    assert!(outcome.failure.is_none());
}

#[tokio::test]
async fn the_json_list_is_the_servers_answer() {
    let listing = list(vec![team()]);
    let api = ScriptedApi::new(list(Vec::new()), vec![listing.clone()]);

    let outcome = operate(&api, command(&["list", "--json"]), &PausedClock::new())
        .await
        .unwrap();

    let printed: CatalogSetListResponse = serde_json::from_str(&outcome.output).unwrap();
    assert_eq!(printed, listing);
}

#[tokio::test]
async fn update_waits_for_the_update_and_fails_only_on_a_problem_from_it() {
    let requested = CatalogSetView {
        requested: true,
        ..team()
    };
    let updating = CatalogSetView {
        updating: true,
        ..team()
    };
    let attempt = start() + chrono::Duration::seconds(5);
    let updated = CatalogSetView {
        commit: Some(NEW_COMMIT.to_string()),
        updated_at: Some(attempt),
        last_attempt_at: Some(attempt),
        ..team()
    };
    let failed_now = CatalogSetView {
        last_attempt_at: Some(attempt),
        problems: vec!["the fetch failed: authentication required".to_string()],
        ..team()
    };
    let failed_before = CatalogSetView {
        problems: vec!["an old fetch failed".to_string()],
        ..team()
    };
    // The client clock is the server's, a day ahead or a day behind: only
    // the server's times decide whether a problem is new.
    let clocks = [
        start(),
        start() + chrono::Duration::days(1),
        start() - chrono::Duration::days(1),
    ];
    let cases = clocks.into_iter().flat_map(|client| {
        [
            (client, updated.clone(), false),
            (client, failed_now.clone(), true),
            (client, failed_before.clone(), false),
        ]
    });
    for (client, end, fails) in cases {
        let api = ScriptedApi::new(
            list(vec![requested.clone()]),
            vec![
                list(vec![updating.clone()]),
                list(vec![updating.clone()]),
                list(vec![end.clone()]),
            ],
        );

        let outcome = operate(&api, command(&["update", "team"]), &PausedClock::at(client))
            .await
            .unwrap();

        assert_eq!(
            *api.requests.lock().unwrap(),
            vec![Some("team".to_string())]
        );
        assert_eq!(
            *api.read_count.lock().unwrap(),
            3,
            "reads until the update ends"
        );
        assert_eq!(
            outcome.failure.is_some(),
            fails,
            "client clock {client}, {end:?}: {outcome:?}"
        );
        if fails {
            assert!(outcome.output.contains("team: the update failed"));
            assert!(outcome.output.contains("authentication required"));
        } else if end.commit.as_deref() == Some(NEW_COMMIT) {
            assert!(outcome.output.contains("team: up to date at fedcba987654"));
        }
    }
}

#[tokio::test]
async fn check_asks_for_a_local_check_and_no_update() {
    let api = ScriptedApi::new(list(vec![team()]), Vec::new());

    let outcome = operate(&api, command(&["check"]), &PausedClock::new())
        .await
        .unwrap();

    assert_eq!(*api.checks.lock().unwrap(), 1);
    assert!(api.requests.lock().unwrap().is_empty());
    assert!(outcome.failure.is_none());
    assert!(
        outcome.output.contains("catalog-set list"),
        "{}",
        outcome.output
    );
}

#[tokio::test]
async fn update_without_wait_returns_after_the_request() {
    let requested = CatalogSetView {
        requested: true,
        ..team()
    };
    let api = ScriptedApi::new(list(vec![requested]), Vec::new());

    let outcome = operate(&api, command(&["update", "--no-wait"]), &PausedClock::new())
        .await
        .unwrap();

    assert_eq!(*api.requests.lock().unwrap(), vec![None], "every set");
    assert_eq!(*api.read_count.lock().unwrap(), 0);
    assert!(outcome.output.contains("team: update requested"));
    assert!(outcome.failure.is_none());
}

#[tokio::test]
async fn update_stops_waiting_after_ten_minutes() {
    let updating = CatalogSetView {
        updating: true,
        ..team()
    };
    let api = ScriptedApi::new(list(vec![updating.clone()]), vec![list(vec![updating])]);

    let outcome = operate(&api, command(&["update", "team"]), &PausedClock::new())
        .await
        .unwrap();

    assert!(outcome.failure.unwrap().contains("10 minutes"));
    assert_eq!(*api.read_count.lock().unwrap(), 300, "one read every 2 s");
    assert!(outcome.output.contains("team: updating"));
}

#[tokio::test]
async fn update_of_an_unknown_prefix_names_it() {
    let api = ScriptedApi::answering(Err(ClientError::NotFound), Vec::new());

    let error = operate(&api, command(&["update", "nope"]), &PausedClock::new())
        .await
        .unwrap_err();

    assert_eq!(
        error.message,
        "No catalog set is registered with the prefix 'nope'."
    );
}

#[tokio::test]
async fn forget_host_key_reaches_the_server_and_says_what_it_forgot() {
    use std::sync::Arc;

    use narsor_engine::catalog_sets::{GitSetFetcher, SetGitFiles, SetSync};
    use narsor_engine::controller_protocol::ProtocolService;
    use narsor_engine::orchestration::ControlPlane;
    use narsor_engine::persistence::ServerStatePaths;
    use narsor_server::api::{start_with_services, ApiServices};
    use narsor_server::catalog_sets::CatalogSets;

    let root = std::env::temp_dir().join(format!("narsor-cli-forget-{}", uuid::Uuid::new_v4()));
    let (catalog, state, status) = (
        root.join("catalog"),
        root.join("state"),
        root.join("status"),
    );
    for dir in [&catalog, &state, &status] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let git = SetGitFiles::under(&status);
    std::fs::write(
        &git.known_hosts,
        "[git.example.com]:2222 ssh-ed25519 AAAA1\nother.example.com ssh-ed25519 AAAA2\n",
    )
    .unwrap();
    let sets = CatalogSets::new(
        SetSync::new(
            &catalog,
            Arc::new(GitSetFetcher::for_local_tests(git.clone())),
            None,
            &status,
        ),
        git.clone(),
    );
    let control = ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(&state)),
        crate::environment_support::seeded_resolver(&state),
    );
    let server = start_with_services(
        catalog,
        ApiServices {
            control: Some(Arc::new(control)),
            catalog_sets: Some(sets),
            ..ApiServices::default()
        },
    )
    .await
    .expect("start the server");
    let client = server.client();
    let forget = |host: &str| command(&["forget-host-key", host]);

    let forgotten = operate(
        &client,
        forget("[git.example.com]:2222"),
        &PausedClock::new(),
    )
    .await
    .unwrap();
    let unknown = operate(&client, forget("git.example.com"), &PausedClock::new())
        .await
        .unwrap();

    assert!(
        forgotten
            .output
            .contains("forgot the SSH host key of [git.example.com]:2222"),
        "{}",
        forgotten.output
    );
    assert!(
        unknown
            .output
            .contains("no SSH host key recorded for git.example.com"),
        "{}",
        unknown.output
    );
    assert_eq!(
        std::fs::read_to_string(&git.known_hosts).unwrap(),
        "other.example.com ssh-ed25519 AAAA2\n"
    );
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
