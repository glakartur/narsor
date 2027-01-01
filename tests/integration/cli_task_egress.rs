//! `narsor-cli egress …` and the blocked egress of the task view, through a
//! fake of the owner's task egress routes ([`EgressApi`]): the command line
//! is parsed by the real parser and run by [`operate`].

use std::collections::VecDeque;
use std::future::ready;
use std::sync::Mutex;

use chrono::{DateTime, Duration, TimeZone, Utc};
use clap::Parser;
use futures::future::BoxFuture;
use narsor::api::ClientError;
use narsor::cli::egress::{operate, EgressApi};
use narsor::cli::task_text::blocked_egress_lines;
use narsor::cli::{Cli, Command};
use narsor_protocol::controller::{
    EgressAppliesTo, EgressAttemptKind, EgressAttemptView, EgressAttemptsView, EgressEntryForm,
    SetEgressEntry, SetTaskEgressRequest, TaskEgressView, TASK_EGRESS_REQUIRED,
    TASK_EGRESS_REVISION_CONFLICT,
};
use narsor_protocol::identifier::TaskId;

const LOCAL_NOTICE: &str = "The egress filter applies only to tasks on Kubernetes.";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap()
}

fn host(name: &str) -> EgressEntryForm {
    EgressEntryForm {
        host: Some(name.to_string()),
        ..EgressEntryForm::default()
    }
}

/// An instance on Kubernetes with the filter on, one own entry and the
/// set `team` bringing `pypi.org`.
fn view() -> TaskEgressView {
    TaskEgressView {
        enabled: true,
        required: false,
        effective_enabled: true,
        applies_to: EgressAppliesTo::Kubernetes,
        own_entries: vec![host("api.example.com")],
        set_entries: vec![SetEgressEntry {
            set: "team".to_string(),
            entry: host("pypi.org"),
        }],
        revision: 7,
    }
}

fn attempt(task: &str, target: &str, port: u16, count: u32) -> EgressAttemptView {
    EgressAttemptView {
        task: TaskId::parse(task).unwrap(),
        target: target.to_string(),
        port,
        kind: EgressAttemptKind::Tls,
        count,
        first_at: now() - Duration::minutes(10),
        last_at: now() - Duration::minutes(2),
    }
}

/// The owner's routes as a fake: it serves `view`, records every write and
/// answers the next write with the next queued refusal, if any.
struct FakeApi {
    view: Mutex<TaskEgressView>,
    writes: Mutex<Vec<SetTaskEgressRequest>>,
    refusals: Mutex<VecDeque<ClientError>>,
    attempts: EgressAttemptsView,
    attempts_asked: Mutex<Vec<Option<TaskId>>>,
}

impl FakeApi {
    fn new(view: TaskEgressView) -> Self {
        Self {
            view: Mutex::new(view),
            writes: Mutex::new(Vec::new()),
            refusals: Mutex::new(VecDeque::new()),
            attempts: EgressAttemptsView::default(),
            attempts_asked: Mutex::new(Vec::new()),
        }
    }

    fn refuse_next_write(self, code: &str) -> Self {
        self.refusals
            .lock()
            .unwrap()
            .push_back(ClientError::Refused {
                code: code.to_string(),
                message: "refused".to_string(),
            });
        self
    }

    fn writes(&self) -> Vec<SetTaskEgressRequest> {
        self.writes.lock().unwrap().clone()
    }
}

impl EgressApi for FakeApi {
    fn control_task_egress(&self) -> BoxFuture<'_, Result<TaskEgressView, ClientError>> {
        Box::pin(ready(Ok(self.view.lock().unwrap().clone())))
    }

    fn control_set_task_egress<'a>(
        &'a self,
        request: &'a SetTaskEgressRequest,
    ) -> BoxFuture<'a, Result<TaskEgressView, ClientError>> {
        self.writes.lock().unwrap().push(request.clone());
        let mut view = self.view.lock().unwrap();
        if let Some(refusal) = self.refusals.lock().unwrap().pop_front() {
            // Someone else wrote meanwhile: the revision moved on.
            view.revision += 1;
            return Box::pin(ready(Err(refusal)));
        }
        view.enabled = request.enabled;
        view.effective_enabled = request.enabled || view.required;
        view.own_entries = request.own_entries.clone();
        view.revision += 1;
        Box::pin(ready(Ok(view.clone())))
    }

    fn control_task_egress_attempts<'a>(
        &'a self,
        task: Option<&'a TaskId>,
    ) -> BoxFuture<'a, Result<EgressAttemptsView, ClientError>> {
        self.attempts_asked.lock().unwrap().push(task.cloned());
        let records = self
            .attempts
            .records
            .iter()
            .filter(|record| task.is_none_or(|task| &record.task == task))
            .cloned()
            .collect();
        Box::pin(ready(Ok(EgressAttemptsView { records })))
    }
}

/// Runs `narsor-cli egress ARGS…` on `api`: what it prints, or its exit
/// code and message.
async fn egress(api: &FakeApi, args: &[&str]) -> Result<String, (i32, String)> {
    let argv = ["narsor-cli", "egress"].iter().chain(args);
    let cli = Cli::try_parse_from(argv).map_err(|error| (2, error.to_string()))?;
    let Command::Egress { command } = cli.command else {
        panic!("an egress command");
    };
    operate(api, command, now)
        .await
        .map_err(|error| (error.exit_code, error.message))
}

#[tokio::test]
async fn off_is_refused_when_the_filter_is_required() {
    let api = FakeApi::new(TaskEgressView {
        required: true,
        ..view()
    })
    .refuse_next_write(TASK_EGRESS_REQUIRED);

    let (code, message) = egress(&api, &["off"]).await.unwrap_err();

    assert_ne!(code, 0);
    assert!(
        message
            .contains("The platform administrator requires the egress filter for this instance."),
        "{message}"
    );
    assert_eq!(api.writes().len(), 1, "a required filter is not retried");
}

#[tokio::test]
async fn status_shows_set_entries_read_only_with_their_prefix() {
    let api = FakeApi::new(TaskEgressView {
        required: true,
        ..view()
    });

    let text = egress(&api, &["status"]).await.unwrap();

    assert!(
        text.contains("team: pypi.org:443 (from set, read-only)"),
        "{text}"
    );
    assert!(text.contains("api.example.com:443"), "{text}");
    assert!(!text.contains("team: api.example.com"), "{text}");
    assert!(text.contains("Required:  yes"), "{text}");
    assert!(!text.contains(LOCAL_NOTICE), "{text}");
}

#[tokio::test]
async fn add_and_remove_change_only_own_entries() {
    let api = FakeApi::new(view());

    egress(
        &api,
        &["add", "git.internal.example:22", "10.2.0.0/16:5432"],
    )
    .await
    .unwrap();
    egress(&api, &["remove", "API.example.com"]).await.unwrap();
    let (code, message) = egress(&api, &["remove", "pypi.org"]).await.unwrap_err();

    let writes = api.writes();
    assert_eq!(writes.len(), 2, "removing a set entry writes nothing");
    assert_eq!(writes[0].revision, 7);
    assert!(writes[0].enabled);
    assert_eq!(
        writes[0].own_entries,
        vec![
            host("api.example.com"),
            EgressEntryForm {
                host: Some("git.internal.example".to_string()),
                cidr: None,
                ports: Some(vec![22]),
            },
            EgressEntryForm {
                host: None,
                cidr: Some("10.2.0.0/16".to_string()),
                ports: Some(vec![5432]),
            },
        ]
    );
    assert_eq!(writes[1].revision, 8);
    assert_eq!(writes[1].own_entries, writes[0].own_entries[1..].to_vec());
    assert_ne!(code, 0);
    assert!(message.contains("set 'team'"), "{message}");
}

#[tokio::test]
async fn a_stale_revision_is_read_again_and_retried_once() {
    let api = FakeApi::new(view())
        .refuse_next_write(TASK_EGRESS_REVISION_CONFLICT)
        .refuse_next_write(TASK_EGRESS_REVISION_CONFLICT)
        .refuse_next_write(TASK_EGRESS_REVISION_CONFLICT);

    let first = egress(&api, &["add", "pypi.org"]).await;

    let writes = api.writes();
    assert_eq!(writes.len(), 2, "one retry only");
    assert_eq!(
        [writes[0].revision, writes[1].revision],
        [7, 8],
        "the retry names the revision read again"
    );
    assert!(first.is_err());

    let second = egress(&api, &["add", "pypi.org"]).await;
    let writes = api.writes();
    assert_eq!(writes.len(), 4);
    assert_eq!(writes[3].revision, 10);
    assert!(second.is_ok(), "{second:?}");
}

#[tokio::test]
async fn attempts_show_one_line_per_record_with_its_task_and_count() {
    let mut api = FakeApi::new(view());
    api.attempts = EgressAttemptsView {
        records: vec![
            attempt("task-a", "other.example.com", 443, 3),
            attempt("task-b", "10.9.0.1", 22, 1),
        ],
    };

    let all = egress(&api, &["attempts"]).await.unwrap();
    let one = egress(&api, &["attempts", "--task", "task-a"])
        .await
        .unwrap();
    let task_view: Vec<String> = blocked_egress_lines(
        &EgressAttemptsView {
            records: vec![attempt("task-a", "other.example.com", 443, 3)],
        },
        now(),
    )
    .into_iter()
    .map(|line| line.text)
    .collect();

    let lines_with = |text: &str, needle: &str| {
        text.lines()
            .filter(|line| line.contains(needle))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let a = lines_with(&all, "other.example.com");
    assert_eq!(a.len(), 1, "{all}");
    assert!(a[0].contains("task-a") && a[0].contains("443") && a[0].contains('3'));
    let b = lines_with(&all, "10.9.0.1");
    assert_eq!(b.len(), 1, "{all}");
    assert!(b[0].contains("task-b") && b[0].contains("22"));
    assert!(!one.contains("task-b"), "{one}");
    assert_eq!(
        *api.attempts_asked.lock().unwrap(),
        vec![None, Some(TaskId::parse("task-a").unwrap())]
    );
    let record = task_view
        .iter()
        .find(|line| line.contains("other.example.com:443"))
        .unwrap_or_else(|| panic!("{task_view:?}"));
    assert!(record.contains("3 attempts"), "{record}");
}

#[tokio::test]
async fn a_local_controller_is_told_the_filter_applies_only_to_kubernetes() {
    for args in [
        &["status"][..],
        &["on"],
        &["off"],
        &["add", "pypi.org"],
        &["remove", "api.example.com"],
        &["attempts"],
    ] {
        let api = FakeApi::new(TaskEgressView {
            applies_to: EgressAppliesTo::Local,
            ..view()
        });

        let text = egress(&api, args).await.unwrap();

        assert!(text.contains(LOCAL_NOTICE), "{args:?}: {text}");
    }
}
