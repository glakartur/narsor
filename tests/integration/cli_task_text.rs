//! The text `narsor task …` prints about a task (`narsor::cli::task_text`):
//! badges and tones, ages and the outcome of an owner command.
//!
//! These were the pure functions of the old remote TUI mode; the commands are
//! their only reader now.

use chrono::{Duration, TimeZone, Utc};
use serde_json::json;

use narsor::api::{ClientError, HarnessSelectionSnapshot};
use narsor::cli::task_text::{
    activity_age, age, attention_lines, command_outcome, conversation_lines, conversation_origin,
    default_harness_line, detail_lines, event_line, header_lines, list_line, next_waiting,
    queue_badge, record_unreadable_detail, refresh_outcome_lines, safe_json, state_hint, Tone,
};
use narsor_engine::controller_protocol::{
    ConversationResponse, ConversationUnavailableReason, ExecutionEventsSource, QueueView,
    TimelineResponse, CONVERSATION_RECORD_UNREADABLE, CONVERSATION_RECORD_UNREADABLE_PREFIX,
};
use narsor_engine::domain::{ExecutionStatus, TaskId};
use narsor_engine::engine::{Position, PositionStatus};
use narsor_engine::orchestration::{
    AttentionKind, ConversationAttemptSummary, HarnessUnavailable, OwnerCommand, QueueReason,
    RunnerState, TaskEvent, TaskEventKind, EXHAUSTION_REASON_PREFIX, UNSPECIFIED_LOSS,
};
use narsor_protocol::api::{PositionUsage, TokenCounts};
use narsor_protocol::controller::{
    EnvironmentDiff, EnvironmentRefreshResult, NamedChanges, OwnerRef, ProvisioningFailureCause,
    TaskOutcomeView, ValueChange,
};

use crate::task_app_support;
use task_app_support::{
    archived, at, exhausted, header_workspace, interrupted, position, queued, quota_refused, task,
    timeline, titled, waiting_on, with_header_workspaces, with_pr, with_runner, QUOTA_MESSAGE,
};

fn queue(reason: QueueReason) -> QueueView {
    QueueView {
        message: reason.describe(),
        reason,
        since: Utc::now(),
    }
}

#[test]
fn each_queue_reason_has_its_own_badge_and_tone() {
    let waiting = queue_badge(&queue(QueueReason::WaitingForCapacity {
        position: 2,
        running: 3,
        limit: 3,
    }));
    assert_eq!(
        (waiting.text.as_str(), waiting.tone),
        ("waiting for slot · 3/3", Tone::Normal)
    );
    let offline = queue_badge(&queue(QueueReason::ControllerOffline));
    assert_eq!(offline.tone, Tone::Warning);
    let unknown = queue_badge(&queue(QueueReason::BackendUnknown {
        detail: "gone".into(),
    }));
    assert_eq!(unknown.tone, Tone::Error);
    assert!(unknown.text.contains("gone"));
    let docker = queue_badge(&queue(QueueReason::DockerNotAnswering));
    assert_eq!(docker.tone, Tone::Warning);
    assert!(
        docker.text.contains("Docker on the controller"),
        "{}",
        docker.text
    );
    let admitted = queue_badge(&queue(QueueReason::Admitted));
    assert_eq!(
        (admitted.text.as_str(), admitted.tone),
        ("starting…", Tone::Good)
    );
}

#[test]
fn ages_are_short_and_never_negative() {
    let now = Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap();
    assert_eq!(age(now, now - Duration::seconds(5)), "5s");
    assert_eq!(age(now, now - Duration::minutes(3)), "3m");
    assert_eq!(age(now, now - Duration::hours(2)), "2h");
    assert_eq!(age(now, now + Duration::seconds(30)), "0s");
}

#[test]
fn activity_ages_use_two_units_when_helpful_and_never_go_negative() {
    assert_eq!(activity_age(0), "<1m");
    assert_eq!(activity_age(59), "<1m");
    assert_eq!(activity_age(12 * 60), "12m");
    assert_eq!(activity_age(130 * 60), "2h 10m");
    assert_eq!(activity_age(24 * 60 * 60), "1d");
    assert_eq!(activity_age(3 * 24 * 60 * 60), "3d");
    assert_eq!(activity_age(-10), "<1m");
}

#[test]
fn a_full_backend_on_resume_is_backend_full_not_a_task_failure() {
    let outcome = command_outcome(
        OwnerCommand::Resume,
        &Err(ClientError::Refused {
            code: "backend_at_capacity".into(),
            message: "backend 'k8s' has no free capacity (3 of 3 slots in use)".into(),
        }),
    );
    assert_eq!(outcome.tone, Tone::Warning);
    assert!(outcome.text.starts_with("Backend full"), "{}", outcome.text);
    assert!(outcome.text.contains("keeps its state"));

    let other = command_outcome(
        OwnerCommand::Pause,
        &Err(ClientError::Refused {
            code: "illegal_command".into(),
            message: "no".into(),
        }),
    );
    assert_eq!(other.tone, Tone::Error);
}

#[test]
fn runner_text_never_reaches_a_terminal_as_control_sequences() {
    use narsor::cli::task_text::conversation_lines;
    use narsor_engine::controller_protocol::ConversationResponse;
    use narsor_engine::orchestration::ConversationAttemptSummary;

    let hostile = "x\u{1b}]0;pwned\u{7}y\u{202e}z";
    let clean = |text: &str| !text.contains('\u{1b}') && !text.contains('\u{202e}');

    let refused = command_outcome(
        OwnerCommand::Pause,
        &Err(ClientError::Refused {
            code: "no".into(),
            message: hostile.into(),
        }),
    );
    assert!(clean(&refused.text), "{:?}", refused.text);

    let unknown = queue_badge(&queue(QueueReason::BackendUnknown {
        detail: hostile.into(),
    }));
    assert!(clean(&unknown.text), "{:?}", unknown.text);

    let conversation = ConversationResponse::Available {
        attempts: vec![ConversationAttemptSummary {
            attempt_id: hostile.into(),
            state_id: Some(hostile.into()),
            entries: 1,
            closed: false,
            last_entry_at: None,
        }],
        observed_at: Utc::now(),
        source: Default::default(),
        recorded_at: None,
    };
    for line in conversation_lines(Utc::now(), &conversation, None) {
        assert!(clean(&line.text), "{:?}", line.text);
    }
}

#[test]
fn a_list_row_shows_the_attention_mark_the_status_and_the_title() {
    let calm = titled(task("t-1", "paused", 1), "NAR-1 login");
    let line = list_line(&calm);
    assert!(line.starts_with("t-1"), "{line}");
    assert!(!line.contains('#'), "the row order is the queue: {line}");
    assert!(line.contains("paused · no slot — NAR-1 login"), "{line}");

    let asking = waiting_on(
        task("t-2", "paused", 2),
        AttentionKind::Question,
        "q-1",
        Some("review"),
    );
    let asking = list_line(&asking);
    assert!(asking.contains("? paused · no slot"), "{asking}");
    assert!(
        asking.ends_with("t-2"),
        "no title, the task id stands in its place: {asking}"
    );

    let wrong = waiting_on(
        task("t-3", "paused", 3),
        AttentionKind::FailedStep,
        "f-1",
        None,
    );
    assert!(list_line(&wrong).contains("! paused · no slot"));
}

#[test]
fn a_list_row_never_carries_what_a_terminal_would_act_on() {
    let hostile = titled(task("t-1", "paused", 1), "x\u{1b}]0;pwned\u{7}y\u{202e}z");
    let line = list_line(&hostile);
    assert!(
        !line.contains('\u{1b}') && !line.contains('\u{202e}'),
        "{line:?}"
    );
}

#[test]
fn the_details_name_the_title_the_workspaces_and_what_the_task_waits_on() {
    let subject = with_header_workspaces(
        titled(
            waiting_on(
                task("t-1", "paused", 1),
                AttentionKind::Approval,
                "pending-7",
                Some("review"),
            ),
            "NAR-1 login",
        ),
        vec![
            {
                let mut code = with_pr(
                    header_workspace("code", "orders-api", "feat/x"),
                    "https://gitlab.example/g/api/-/merge_requests/42",
                );
                code.added = Some(120);
                code.removed = Some(34);
                code
            },
            header_workspace("docs", "orders-docs", "main"),
        ],
    );
    let text: Vec<String> = detail_lines(&subject, None, None)
        .into_iter()
        .map(|line| line.text)
        .collect();
    let has = |needle: &str| text.iter().any(|line| line.contains(needle));
    assert!(has("Title      NAR-1 login"), "{text:#?}");
    assert!(
        has("Workspace  code  orders-api  feat/x → main  +120 −34  PR #42 <https://gitlab.example/g/api/-/merge_requests/42>"),
        "{text:#?}"
    );
    assert!(has("Workspace  docs  orders-docs  main"), "{text:#?}");
    assert!(
        has("Waiting    ? approval in 'review' for 0s (id pending-7)"),
        "{text:#?}"
    );
    assert!(header_lines(&task("t-2", "paused", 1)).is_empty());
    assert!(attention_lines(&task("t-2", "paused", 1)).is_empty());
}

#[test]
fn a_quota_refusal_says_what_it_means_what_to_do_and_keeps_the_backends_message() {
    // #308.
    let text: Vec<String> = detail_lines(&quota_refused("t-1"), None, None)
        .into_iter()
        .map(|line| line.text)
        .collect();
    let has = |needle: &str| text.iter().any(|line| line.contains(needle));
    assert!(
        has("Cause      The cluster quota has no room for the workload of this task."),
        "{text:#?}"
    );
    assert!(has("Next step  Free resources"), "{text:#?}");
    assert!(has(&format!("Detail     {QUOTA_MESSAGE}")), "{text:#?}");
}

#[test]
fn the_details_of_a_lost_task_show_how_its_removed_runner_ended() {
    // #325: the dead working Pod is removed; its exit reason and last log
    // lines stay in the loss record, and the details show them.
    let mut subject = task_app_support::exhausted(
        task("t-1", "interrupted", 1),
        "could not resume automatically: the runner cannot get the secret 'github-token'",
    );
    subject.resume.last_loss = Some(narsor_protocol::controller::WorkloadLoss {
        from: RunnerState::Running,
        at: Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap(),
        lease_epoch: 1,
        reason: Some("the runner's workload exited with code 3".into()),
        cause: None,
        termination: Some(narsor_protocol::controller::WorkloadTermination::new(
            Some(3),
            Some("Error".into()),
            Some("starting\nsecret 'github-token' cannot be delivered\x1b[31m\n".into()),
        )),
        runner_problem: None,
    });

    let text: Vec<String> = detail_lines(&subject, None, None)
        .into_iter()
        .map(|line| line.text)
        .collect();

    let has = |needle: &str| text.iter().any(|line| line.contains(needle));
    assert!(
        has("Ended      the runner exited with code 3 (Error)"),
        "{text:#?}"
    );
    assert!(has("Last lines"), "{text:#?}");
    assert!(
        text.iter()
            .any(|line| line.ends_with("secret 'github-token' cannot be delivered[31m")),
        "the escape character is dropped: {text:#?}"
    );
    let running = detail_lines(&task("t-2", "running", 1), None, None);
    assert!(!running.iter().any(|line| line.text.starts_with("Ended")));
}

#[test]
fn an_unschedulable_failure_promises_a_retry_only_while_narsor_still_tries() {
    // #308: past the resume limit the owner has to start the task.
    for (retries_stopped, next_step) in [
        (false, "Next step  Narsor tries again by itself."),
        (true, "Next step  Narsor stopped trying."),
    ] {
        let mut subject = quota_refused("t-1");
        subject
            .observation
            .as_mut()
            .expect("an observation")
            .summary
            .cause = Some(ProvisioningFailureCause::Unschedulable);
        if !retries_stopped {
            subject.resume.exhausted = None;
        }

        let text: Vec<String> = detail_lines(&subject, None, None)
            .into_iter()
            .map(|line| line.text)
            .collect();

        assert!(
            text.iter().any(|line| line.starts_with(next_step)),
            "{retries_stopped}: {text:#?}"
        );
    }
}

#[test]
fn a_pull_request_address_that_is_not_http_is_not_printed() {
    let mut subject = task("t-1", "paused", 1);
    let mut code = header_workspace("code", "orders-api", "feat/x");
    code.pr = Some("42".into());
    code.pr_url = Some("javascript:alert(1)".into());
    subject.workspaces = vec![code];
    let lines = header_lines(&subject);
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0].text,
        "Workspace  code  orders-api  feat/x → main  PR #42"
    );
}

#[test]
fn the_next_waiting_task_follows_the_list_and_wraps_round() {
    let tasks = vec![
        waiting_on(queued("a", 1), AttentionKind::Question, "q", None),
        queued("b", 2),
        waiting_on(queued("c", 3), AttentionKind::Problem, "p", None),
    ];
    assert_eq!(next_waiting(&tasks, "a").unwrap().task_id.as_str(), "c");
    assert_eq!(next_waiting(&tasks, "b").unwrap().task_id.as_str(), "c");
    assert_eq!(next_waiting(&tasks, "c").unwrap().task_id.as_str(), "a");
    let alone = vec![waiting_on(
        queued("a", 1),
        AttentionKind::Question,
        "q",
        None,
    )];
    assert!(next_waiting(&alone, "a").is_none());
}

#[test]
fn json_output_is_valid_and_free_of_invisible_characters() {
    let hostile = titled(task("t-1", "paused", 1), "a\u{202e}b\u{1b}c");
    let text = safe_json(&vec![hostile]).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed[0]["task_id"], "t-1");
    assert_eq!(parsed[0]["title"], "abc");
    assert!(!text.contains('\u{202e}'));
}

fn selection(override_harness: Option<&str>) -> HarnessSelectionSnapshot {
    HarnessSelectionSnapshot {
        supported: vec![
            "claude-code".into(),
            "codex".into(),
            "github-copilot".into(),
            "opencode".into(),
        ],
        configured: "claude-code".into(),
        override_harness: override_harness.map(str::to_string),
        effective: override_harness.unwrap_or("claude-code").to_string(),
        revision: 0,
    }
}

#[test]
fn the_default_harness_line_says_where_the_harness_comes_from() {
    assert_eq!(
        default_harness_line(&selection(None)),
        "default harness: claude-code (configured)"
    );
    assert_eq!(
        default_harness_line(&selection(Some("opencode"))),
        "default harness: opencode (override; configured claude-code)"
    );
}

#[test]
fn the_default_harness_line_drops_invisible_characters() {
    let line = default_harness_line(&selection(Some("open\u{1b}[2Jcode\u{202e}")));
    assert!(
        !line.contains('\u{1b}') && !line.contains('\u{202e}'),
        "{line:?}"
    );
}

#[test]
fn the_details_say_when_the_task_cannot_follow_the_default_harness() {
    let mut subject = with_runner(task("t-1", "running", 1), ExecutionStatus::Running, "build");
    let lines = |subject: &narsor_engine::controller_protocol::TaskSummary| {
        detail_lines(subject, None, None)
            .into_iter()
            .filter(|line| line.text.starts_with("Harness "))
            .collect::<Vec<_>>()
    };
    assert!(lines(&subject).is_empty(), "nothing while it follows");

    subject.runner.as_mut().unwrap().default_harness_unavailable = Some(HarnessUnavailable {
        harness: "open\u{1b}[2Jcode".into(),
        kept: "claude-code".into(),
        reason: "backend 'k8s' runs only\u{202e} claude-code".into(),
    });
    let shown = lines(&subject);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(
        shown[0].text,
        "Harness    open[2Jcode unavailable here, keeping claude-code: \
         backend 'k8s' runs only claude-code"
    );
    assert_eq!(shown[0].tone, Tone::Warning);
}

fn attempt(id: &str, entries: u64) -> ConversationAttemptSummary {
    ConversationAttemptSummary {
        attempt_id: id.to_string(),
        state_id: Some("build".to_string()),
        entries,
        closed: true,
        last_entry_at: None,
    }
}

fn stored(
    attempts: Vec<ConversationAttemptSummary>,
    recorded_at: Option<chrono::DateTime<Utc>>,
) -> ConversationResponse {
    ConversationResponse::Available {
        attempts,
        observed_at: at(),
        source: ExecutionEventsSource::Storage,
        recorded_at,
    }
}

#[test]
fn a_conversation_from_storage_says_how_old_its_record_is() {
    let lines = conversation_lines(
        at(),
        &stored(vec![attempt("a-1", 3)], Some(at() - Duration::minutes(5))),
        None,
    );
    assert_eq!(
        lines[0].text,
        "Conversation from record, 5 min old — 1 attempt(s) (c: read)"
    );
    assert_eq!(lines[0].tone, Tone::Normal);
    assert_eq!(lines.len(), 2, "the attempt follows: {lines:?}");
}

#[test]
fn a_record_age_reads_like_the_tui_buckets() {
    let origin = |seconds: i64| {
        conversation_origin(
            at(),
            ExecutionEventsSource::Storage,
            Some(at() - Duration::seconds(seconds)),
        )
    };
    assert_eq!(origin(10), "Conversation from record, written just now");
    assert_eq!(origin(-30), "Conversation from record, written just now");
    assert_eq!(origin(59 * 60), "Conversation from record, 59 min old");
    assert_eq!(origin(3 * 3600 + 5), "Conversation from record, 3 h old");
    assert_eq!(origin(2 * 86_400), "Conversation from record, 2 d old");
    assert_eq!(
        conversation_origin(at(), ExecutionEventsSource::Storage, None),
        "Conversation from record"
    );
    assert_eq!(
        conversation_origin(at(), ExecutionEventsSource::Runner, Some(at())),
        "Conversation live"
    );
}

#[test]
fn a_conversation_from_the_runner_is_live() {
    let live = ConversationResponse::Available {
        attempts: vec![attempt("a-1", 3)],
        observed_at: at() - Duration::seconds(4),
        source: ExecutionEventsSource::Runner,
        recorded_at: None,
    };
    let lines = conversation_lines(at(), &live, None);
    assert_eq!(
        lines[0].text,
        "Conversation live — 1 attempt(s), reported 4s ago (c: read)"
    );
    assert_eq!(lines[0].tone, Tone::Good);
}

/// A task whose runner took its last snapshot 10 min ago and last made
/// contact `contact` seconds ago (or has no contact time).
fn quiet_runner_task(contact: Option<i64>) -> narsor_engine::controller_protocol::TaskSummary {
    let mut subject = with_runner(
        task("t-1", "running", 1),
        ExecutionStatus::Running,
        "review",
    );
    let runner = subject.runner.as_mut().unwrap();
    runner.observed_at = at() - Duration::minutes(10);
    runner.last_contact_at = contact.map(|seconds| at() - Duration::seconds(seconds));
    subject
}

#[test]
fn an_idle_runner_shows_its_last_contact_not_its_old_snapshot() {
    let subject = quiet_runner_task(Some(5));
    let mut old_timeline = timeline(
        "t-1",
        vec![position("review", PositionStatus::Succeeded)],
        None,
    );
    old_timeline.observed_at = Some(at() - Duration::minutes(10));
    let live = ConversationResponse::Available {
        attempts: Vec::new(),
        observed_at: at() - Duration::minutes(10),
        source: ExecutionEventsSource::Runner,
        recorded_at: None,
    };
    let unavailable = ConversationResponse::Unavailable {
        reason: ConversationUnavailableReason::RunnerUnreachable,
        last_attempts: Vec::new(),
        observed_at: Some(at() - Duration::minutes(10)),
        message: None,
    };

    let detail: Vec<String> = detail_lines(&subject, Some(&old_timeline), Some(&live))
        .into_iter()
        .map(|line| line.text)
        .collect();
    let find = |prefix: &str| {
        detail
            .iter()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix}: {detail:?}"))
    };
    assert!(
        find("Runner").ends_with("— last contact 5s ago"),
        "{detail:?}"
    );
    assert!(find("Timeline").contains("reported 5s ago"), "{detail:?}");
    assert!(
        find("Conversation").contains("reported 5s ago"),
        "{detail:?}"
    );

    let contact = subject.runner.as_ref().unwrap().last_contact_at;
    let lines = conversation_lines(at(), &unavailable, contact);
    assert!(
        lines[0].text.ends_with("last safe summary from 5s ago"),
        "{lines:?}"
    );
}

#[test]
fn a_runner_without_a_contact_time_shows_the_age_of_its_snapshot() {
    let subject = quiet_runner_task(None);
    let mut old_timeline = timeline(
        "t-1",
        vec![position("review", PositionStatus::Succeeded)],
        None,
    );
    old_timeline.observed_at = Some(at() - Duration::minutes(10));
    let live = ConversationResponse::Available {
        attempts: Vec::new(),
        observed_at: at() - Duration::minutes(10),
        source: ExecutionEventsSource::Runner,
        recorded_at: None,
    };

    let detail: Vec<String> = detail_lines(&subject, Some(&old_timeline), Some(&live))
        .into_iter()
        .map(|line| line.text)
        .collect();
    let find = |prefix: &str| detail.iter().find(|line| line.starts_with(prefix)).unwrap();
    assert!(
        find("Runner").ends_with("— last contact 10m ago"),
        "{detail:?}"
    );
    assert!(find("Timeline").contains("reported 10m ago"), "{detail:?}");
    assert!(
        find("Conversation").contains("reported 10m ago"),
        "{detail:?}"
    );
}

#[test]
fn a_conversation_without_a_source_from_an_older_server_is_live() {
    let older: ConversationResponse = serde_json::from_value(serde_json::json!({
        "status": "available",
        "attempts": [],
        "observed_at": at(),
    }))
    .unwrap();
    let lines = conversation_lines(at(), &older, None);
    assert!(lines[0].text.starts_with("Conversation live"), "{lines:?}");
}

#[test]
fn an_empty_record_says_nothing_was_recorded() {
    let lines = conversation_lines(at(), &stored(Vec::new(), None), None);
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0].text,
        "Conversation from record — nothing was recorded"
    );
    assert_eq!(lines[0].tone, Tone::Muted);
}

#[test]
fn an_unreadable_record_shows_what_went_wrong_once() {
    let unreadable = ConversationResponse::Unavailable {
        reason: ConversationUnavailableReason::StorageUnreadable,
        last_attempts: Vec::new(),
        observed_at: None,
        message: Some(format!(
            "{CONVERSATION_RECORD_UNREADABLE_PREFIX}permission denied\u{1b}[2J"
        )),
    };
    let lines = conversation_lines(at(), &unreadable, None);
    assert_eq!(
        lines[0].text,
        "Conversation unavailable: its record could not be read: permission denied[2J"
    );
    assert_eq!(lines[0].tone, Tone::Warning);

    let plain = ConversationResponse::Unavailable {
        reason: ConversationUnavailableReason::Paused,
        last_attempts: Vec::new(),
        observed_at: None,
        message: None,
    };
    assert_eq!(
        conversation_lines(at(), &plain, None)[0].text,
        "Conversation unavailable: the task is paused; its compute is gone"
    );
}

#[test]
fn a_refused_page_of_an_unreadable_record_gives_its_detail() {
    let refused = ClientError::Refused {
        code: CONVERSATION_RECORD_UNREADABLE.to_string(),
        message: format!("{CONVERSATION_RECORD_UNREADABLE_PREFIX}disk on fire"),
    };
    assert_eq!(
        record_unreadable_detail(&refused).as_deref(),
        Some("disk on fire")
    );
    let other = ClientError::Refused {
        code: "conversation_unavailable".to_string(),
        message: "no runner".to_string(),
    };
    assert_eq!(record_unreadable_detail(&other), None);
}

fn resume_event(kind: TaskEventKind) -> TaskEvent {
    TaskEvent {
        sequence: 7,
        task_id: TaskId::parse("t-1").unwrap(),
        at: at(),
        runner_state: RunnerState::Interrupted,
        generation: 2,
        kind,
    }
}

#[test]
fn an_automatic_resume_event_names_the_attempt_and_the_limit() {
    let line = event_line(&resume_event(TaskEventKind::AutoResumed {
        attempt: 2,
        limit: 5,
        loss_reason: None,
    }));
    assert!(
        line.ends_with("resumed automatically after runner loss (attempt 2/5)"),
        "{line}"
    );
    assert!(line.contains("interrupted"), "{line}");
}

#[test]
fn an_automatic_resume_after_an_uncounted_restart_names_no_attempt() {
    let line = event_line(&resume_event(TaskEventKind::AutoResumed {
        attempt: 0,
        limit: 5,
        loss_reason: None,
    }));
    assert!(
        line.ends_with(
            "resumed automatically after a controller restart lost the runner \
             (not counted toward the 5 attempts)"
        ),
        "{line}"
    );
    assert!(!line.contains("attempt 0"), "{line}");
}

#[test]
fn an_exhaustion_event_names_the_attempts_and_the_loss_once() {
    let line = event_line(&resume_event(TaskEventKind::AutoResumeExhausted {
        attempts: 5,
        reason: format!("{EXHAUSTION_REASON_PREFIX}pod evicted\u{1b}[2J"),
    }));
    assert!(
        line.ends_with("automatic resume gave up after 5 attempts: pod evicted[2J"),
        "{line}"
    );
    assert!(!line.contains(EXHAUSTION_REASON_PREFIX), "{line}");

    let single = event_line(&resume_event(TaskEventKind::AutoResumeExhausted {
        attempts: 1,
        reason: format!("{EXHAUSTION_REASON_PREFIX}{UNSPECIFIED_LOSS}"),
    }));
    assert!(
        single.ends_with(&format!(
            "automatic resume gave up after 1 attempt: {UNSPECIFIED_LOSS}"
        )),
        "{single}"
    );
}

fn refresh_diff() -> Box<EnvironmentDiff> {
    Box::new(EnvironmentDiff {
        task_image_components: NamedChanges {
            added: vec!["cargo".into(), "jq".into()],
            removed: vec!["node".into()],
            changed: vec![],
        },
        profile: Some(ValueChange {
            before: Some("default v1".into()),
            after: Some("default v2".into()),
        }),
        ..EnvironmentDiff::default()
    })
}

#[test]
fn a_refresh_request_says_the_controller_assembles_it_at_the_next_start() {
    let lines = refresh_outcome_lines(
        "t-1",
        &EnvironmentRefreshResult::Requested { generation: 8 },
    );
    let text = lines.join("\n");
    assert!(text.contains("requested, now generation 8"), "{text}");
    assert!(text.contains("narsor-cli task events t-1"), "{text}");
}

#[test]
fn a_refresh_event_names_who_refreshed_and_the_change_count() {
    let line = event_line(&resume_event(TaskEventKind::EnvironmentRefreshed {
        requested_by: OwnerRef("alice".into()),
        old_identity: format!("sha256:{}", "a".repeat(64)),
        new_identity: format!("sha256:{}", "b".repeat(64)),
        diff: refresh_diff(),
    }));
    assert!(
        line.contains("environment refreshed by alice: 4 change(s), aaaaaaaaaaaa → bbbbbbbbbbbb"),
        "{line}"
    );
    assert!(
        line.contains("task image components: added cargo, jq; removed node"),
        "{line}"
    );
    assert!(line.contains("profile: default v1 → default v2"), "{line}");
    assert!(!line.contains("tools"), "unchanged parts stay out: {line}");
}

#[test]
fn show_on_an_interrupted_task_tells_what_it_waits_for() {
    let hint = |subject| state_hint(&subject).unwrap();

    let planned = hint(interrupted("t-1", RunnerState::Running, 2, true));
    assert!(
        planned.text.contains("resumed automatically (attempt 2/5)"),
        "{planned:?}"
    );
    assert_eq!(planned.tone, Tone::Warning);

    let gave_up = hint(exhausted(
        interrupted("t-1", RunnerState::Running, 5, false),
        &format!("{EXHAUSTION_REASON_PREFIX}pod evicted"),
    ));
    assert!(
        gave_up
            .text
            .starts_with("could not resume automatically: pod evicted; it still holds"),
        "{gave_up:?}"
    );
    assert_eq!(gave_up.tone, Tone::Error);

    let pausing = hint(interrupted("t-1", RunnerState::PauseRequested, 1, false));
    assert!(
        pausing
            .text
            .starts_with("the workload was lost while pausing"),
        "{pausing:?}"
    );
    assert_eq!(pausing.tone, Tone::Error);

    let older = hint(task("t-1", "interrupted", 1));
    assert!(
        older
            .text
            .starts_with("the workload was lost; it still holds"),
        "{older:?}"
    );
    for line in [&planned, &gave_up, &pausing, &older] {
        assert!(!line.text.contains("on its own"), "{line:?}");
    }

    let detail = detail_lines(
        &interrupted("t-1", RunnerState::Running, 3, true),
        None,
        None,
    );
    assert!(
        detail
            .iter()
            .any(|line| line.text.contains("(attempt 3/5)")),
        "{detail:?}"
    );
}

#[test]
fn the_task_text_shows_the_state_and_whether_a_slot_is_held() {
    use narsor_engine::orchestration::TaskState;
    use task_app_support::without_slot;

    let finished = without_slot(titled(
        with_runner(
            task("t-1", "running", 1),
            ExecutionStatus::Completed,
            "done",
        ),
        "NAR-1",
    ));
    assert_eq!(finished.state, TaskState::Finished);
    let line = list_line(&finished);
    assert!(line.contains("done · no slot — NAR-1"), "{line}");
    let detail = detail_lines(&finished, None, None);
    assert!(
        detail
            .iter()
            .any(|line| line.text.starts_with("State      done · no slot")),
        "{detail:?}"
    );

    let running = with_runner(task("t-2", "running", 2), ExecutionStatus::Running, "edit");
    assert!(list_line(&running).contains("running"), "running");
    assert!(!list_line(&running).contains("no slot"));
    let detail = detail_lines(&running, None, None);
    assert!(
        detail
            .iter()
            .any(|line| line.text.starts_with("State      running · slot held")),
        "{detail:?}"
    );

    let asking = without_slot(task_app_support::with_pending(
        task("t-3", "running", 3),
        serde_json::json!({
            "execution_id": "exec-1",
            "state_id": "plan",
            "action_execution_id": "act-1",
            "instruction": "Which one?",
            "fields": [{ "name": "answer", "type": "text" }],
            "outputs": [],
            "episode": "ep-1",
            "requested_at": "2026-10-09T11:54:00Z"
        }),
    ));
    assert_eq!(asking.state, TaskState::HumanNeeded);
    let hint = state_hint(&asking).unwrap();
    assert!(hint.text.contains("holds no slot"), "{hint:?}");
    assert!(list_line(&asking).contains("awaiting input · no slot"));
}

fn local_clock(at: chrono::DateTime<Utc>) -> String {
    at.with_timezone(&chrono::Local).format("%H:%M").to_string()
}

#[test]
fn a_task_waiting_for_the_usage_limit_names_the_harness_and_the_resume_time() {
    use narsor_engine::orchestration::TaskState;
    use task_app_support::{usage_limit, usage_waiting};

    let resumes_at = at() + Duration::minutes(195);
    let waiting = usage_waiting("t-1", 1, usage_limit("claude-code", resumes_at));
    assert_eq!(waiting.state, TaskState::Paused);

    let hint = state_hint(&waiting).expect("a hint").text;
    let expected = format!(
        "usage limit of claude-code — resumes at {}",
        local_clock(resumes_at)
    );
    assert!(hint.contains(&expected), "{hint}");
    let detail = detail_lines(&waiting, None, None);
    assert!(
        detail.iter().any(|line| line.text.contains(&expected)),
        "{detail:?}"
    );
}

#[test]
fn a_pause_reason_this_version_does_not_know_reads_as_a_plain_pause() {
    use task_app_support::usage_waiting;

    let unknown = usage_waiting(
        "t-1",
        1,
        json!({ "kind": "credit_exhausted", "until": at() }),
    );
    let plain = task("t-1", "stopped", 1);
    let hint = state_hint(&unknown).expect("a hint");
    assert_eq!(Some(hint.clone()), state_hint(&plain));
    assert!(hint.text.starts_with("paused at a safe point"), "{hint:?}");
}

#[test]
fn a_summary_without_a_state_reads_as_unknown_and_never_panics() {
    let mut value = serde_json::to_value(task("t-1", "running", 1)).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("state");
    object.remove("holds_slot");
    let old: narsor_engine::controller_protocol::TaskSummary =
        serde_json::from_value(value).unwrap();
    assert!(list_line(&old).contains("unknown"));
    assert!(state_hint(&old).is_none());
    assert!(!detail_lines(&old, None, None).is_empty());
}

#[test]
fn a_resume_that_waits_for_a_slot_says_so() {
    use narsor_engine::orchestration::TaskState;

    let mut resumed = task("t-1", "queued", 1);
    resumed.state = TaskState::Queued;
    let response = |queued_for_slot| narsor_engine::controller_protocol::OwnerCommandResponse {
        receipt: serde_json::from_value(serde_json::json!({
            "idempotency_key": "k",
            "command": "resume",
            "expected_generation": 1,
            "accepted_at": at(),
            "generation_after": 2,
            "runner_state_after": "queued",
            "revision": 5,
            "actor": "owner",
        }))
        .expect("a receipt"),
        replayed: false,
        task: resumed.clone(),
        queued_for_slot,
    };
    let waits = command_outcome(OwnerCommand::Resume, &Ok(response(true)));
    assert!(
        waits.text.contains("waits first in the queue for a slot"),
        "{waits:?}"
    );
    let starts = command_outcome(OwnerCommand::Resume, &Ok(response(false)));
    assert!(!starts.text.contains("waits"), "{starts:?}");
}

#[test]
fn the_details_show_where_the_gate_scripts_stand_and_what_the_owner_can_do() {
    // The CLI shows what the TUI's gate overlay shows: the phase, each
    // script with its attempts, error and next attempt, the catalogue file
    // it waits for, and the held exit. The gate hint is for a task that
    // still waits at the gate, not for one that ended there.
    let error = "the source API is down";
    let entry_failed = json!([
        {"automation": "gitlab-mr-label", "hook": "in", "status": "failed",
         "attempts": 3, "max_attempts": 3, "last_error": error},
        {"automation": "gitlab-mr-label", "hook": "out", "status": "pending",
         "attempts": 0, "max_attempts": 3},
    ]);
    let cases = [
        (
            None,
            "entry_failed",
            entry_failed.clone(),
            None,
            vec![
                "Gate       scripts of queue mr-review: entry failed",
                "  in  gitlab-mr-label: failed, attempt 3 of 3 · the source API is down",
                "  out gitlab-mr-label: pending, attempt 0 of 3",
            ],
            Some((
                "the entry script failed: answer the gate or restart the step (narsor-cli task restart-step)",
                Tone::Error,
            )),
        ),
        (
            None,
            "exiting",
            json!([
                {"automation": "gitlab-mr-label", "hook": "out", "status": "pending",
                 "attempts": 1, "max_attempts": 3, "last_error": error,
                 "log": [{"attempt": 1, "at": at(), "error": error,
                          "retry_at": at() + Duration::seconds(10)}]},
            ]),
            Some(json!({"choice": "check_feedback", "author": "person"})),
            vec![
                "Gate       scripts of queue mr-review: exiting",
                "  out gitlab-mr-label: pending, attempt 1 of 3 · the source API is down · next attempt in 10s",
                "  exit held: check_feedback by person",
            ],
            Some((
                "the exit is held while the exit scripts run; it reaches the runner once they end",
                Tone::Normal,
            )),
        ),
        (
            None,
            "entering",
            json!([
                {"automation": "gitlab-mr-label", "hook": "in", "status": "pending",
                 "attempts": 0, "max_attempts": 3, "waiting_for": "queues/mr-review.yaml"},
            ]),
            None,
            vec![
                "  in  gitlab-mr-label: pending, attempt 0 of 3 · waits for the catalogue file \
                 queues/mr-review.yaml: an operator fixes or removes it, or restart the step",
            ],
            None,
        ),
        (
            Some(ExecutionStatus::Failed),
            "entry_failed",
            entry_failed,
            None,
            vec!["Gate       scripts of queue mr-review: entry failed"],
            None,
        ),
    ];
    for (ended, phase, hooks, exit, expected, hint) in cases {
        let mut subject = task("t-1", "running", 1);
        if let Some(status) = ended {
            subject = with_runner(subject, status, "review_work");
        }
        subject.gate_automation = serde_json::from_value(json!({
            "step": "review_work", "queue": "mr-review", "episode": "input-1",
            "phase": phase, "hooks": hooks, "exit": exit,
        }))
        .unwrap();

        let text: Vec<String> = detail_lines(&subject, None, None)
            .into_iter()
            .map(|line| line.text)
            .collect();
        for line in expected {
            assert!(
                text.iter().any(|shown| shown == line),
                "{ended:?} {phase}: {line}\n{text:#?}"
            );
        }
        let shown = state_hint(&subject);
        match hint {
            Some(hint) => {
                let shown = shown.expect("a hint");
                assert_eq!((shown.text.as_str(), shown.tone), hint, "{phase}");
            }
            None => assert!(
                shown
                    .as_ref()
                    .is_none_or(|shown| !shown.text.contains("gate")
                        && !shown.text.contains("exit scripts")),
                "{ended:?} {phase}: {shown:?}"
            ),
        }
    }
}

#[test]
fn task_details_explain_when_gate_scripts_need_a_published_runtime() {
    let mut subject = task("t-1", "running", 1);
    subject.gate_automation = serde_json::from_value(json!({
        "step": "review_work",
        "queue": "mr-review",
        "episode": "input-1",
        "phase": "entering",
        "problem": "runtime-automation is not published",
        "hooks": [],
    }))
    .unwrap();

    let text: Vec<String> = detail_lines(&subject, None, None)
        .into_iter()
        .map(|line| line.text)
        .collect();

    assert!(text.iter().any(|line| {
        line == "  automation scripts waiting: runtime-automation is not published"
    }));
}

#[test]
fn a_stopped_gate_says_the_scripts_wait_for_the_owner_not_for_the_entry_scripts() {
    let mut subject = task("t-1", "running", 1);
    subject.gate_automation = serde_json::from_value(json!({
        "step": "review_work",
        "queue": "mr-review",
        "episode": "input-1",
        "phase": "entering",
        "hooks": [],
    }))
    .unwrap();
    let gate_text = |subject: &narsor_protocol::controller::TaskSummary| -> String {
        detail_lines(subject, None, None)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(gate_text(&subject).contains("waiting for the entry scripts"));

    subject.owner_stop = true;
    let stopped = gate_text(&subject);
    assert!(stopped.contains("stopped by the owner"), "{stopped}");
    assert!(!stopped.contains("entry scripts"), "{stopped}");
}

// ---------------------------------------------------------------------------
// An archived task's run (`task show`)
// ---------------------------------------------------------------------------

fn reported_step(state: &str, model: &str, cost_usd: Option<f64>) -> Position {
    let mut step = position(state, PositionStatus::Succeeded);
    step.ended_at = Some(at() + Duration::minutes(4));
    step.harness = Some("claude-code".into());
    step.model = Some(model.into());
    step.usage = Some(PositionUsage {
        total: Some(TokenCounts {
            input: 1_500,
            output: 72_000,
            ..TokenCounts::default()
        }),
        cost_usd,
        ..PositionUsage::default()
    });
    step
}

fn archived_show(timeline: Option<TimelineResponse>) -> Vec<String> {
    detail_lines(&archived("t-9", "NAR-9 done", 1), timeline.as_ref(), None)
        .into_iter()
        .map(|line| line.text)
        .collect()
}

#[test]
fn show_of_an_archived_task_lists_each_step_with_its_model_and_cost() {
    let steps = vec![
        reported_step("plan", "opus", Some(0.5)),
        reported_step("build", "sonnet", Some(1.25)),
    ];

    let text = archived_show(Some(timeline("t-9", steps, None)));

    let has = |needle: &str| text.iter().any(|line| line.contains(needle));
    assert!(has("Timeline   2 step(s), kept at archive"), "{text:#?}");
    assert!(has("Usage      total $1.75"), "{text:#?}");
    assert!(
        has("  plan #1  succeeded  agent  2026-10-09 12:00:00 → 12:04:00"),
        "{text:#?}"
    );
    assert!(
        has("      claude-code · opus · ↑1.5k ↓72k · $0.50"),
        "{text:#?}"
    );
    assert!(
        has("      claude-code · sonnet · ↑1.5k ↓72k · $1.25"),
        "{text:#?}"
    );
}

#[test]
fn a_step_without_a_reported_cost_shows_no_cost() {
    let text = archived_show(Some(timeline(
        "t-9",
        vec![reported_step("plan", "opus", None)],
        None,
    )));

    let step = text
        .iter()
        .find(|line| line.contains("claude-code · opus"))
        .expect("the step's usage line");
    assert!(!step.contains('$'), "{text:#?}");
}

#[test]
fn an_archived_task_without_a_timeline_says_its_storage_was_deleted() {
    let mut nothing = timeline("t-9", Vec::new(), None);
    nothing.timeline = None;

    let text = archived_show(Some(nothing));

    assert!(
        text.iter()
            .any(|line| line == "Timeline   storage deleted at archive, no steps were kept"),
        "{text:#?}"
    );
    assert!(!text
        .iter()
        .any(|line| line.contains("not reported yet") && line.starts_with("Timeline")));
}

#[test]
fn a_stopped_task_says_its_exit_waits_for_the_resume_not_for_scripts() {
    let exit = json!({"choice": "check_feedback", "author": "person", "waits_for_resume": true});
    let mut subject = task("t-1", "stopped", 1);
    subject.ordered_exit = serde_json::from_value(exit.clone()).unwrap();
    subject.gate_automation = serde_json::from_value(json!({
        "step": "review_work", "queue": "mr-review", "episode": "input-1",
        "phase": "released", "hooks": [], "exit": exit,
    }))
    .unwrap();

    let text: Vec<String> = detail_lines(&subject, None, None)
        .into_iter()
        .map(|line| line.text)
        .collect();

    let expected = "  exit: check_feedback by person, waits for the resume of the task";
    assert!(text.iter().any(|line| line == expected), "{text:#?}");
    let hint = state_hint(&subject).expect("a hint").text;
    assert!(hint.contains("the exit check_feedback waits"), "{hint}");
}

// ---------------------------------------------------------------------------
// The forced archive (`task archive --force`) and its marker in History
// ---------------------------------------------------------------------------

fn outcome(kind: &str, status: Option<&str>, forced: bool) -> TaskOutcomeView {
    serde_json::from_value(json!({"kind": kind, "status": status, "forced": forced}))
        .expect("an outcome")
}

#[test]
fn the_force_question_names_the_task_and_what_is_lost() {
    let subject = titled(task("t-1", "running", 1), "NAR-1 broken build");

    let question = narsor::cli::task_text::force_archive_question(&subject);

    for needle in [
        "t-1",
        "NAR-1 broken build",
        "workload and storage",
        "cannot be restored",
        "out scripts will not run",
        "[y/N]",
    ] {
        assert!(question.contains(needle), "{needle}: {question}");
    }
}

#[test]
fn the_timeout_report_names_each_remaining_part() {
    // Covers AE4.
    let part = |part: &str, name: &str, removal: &str| json!({"part": part, "name": name, "removal": removal});
    let storage = part(
        "storage",
        "PVC narsor-t-1-storage",
        "kubectl -n ns delete pvc narsor-t-1-storage",
    );
    let workload = part(
        "workload",
        "Pod narsor-t-1",
        "kubectl -n ns delete pod narsor-t-1 --grace-period=0 --force",
    );
    let reader = part(
        "reader",
        "Pod narsor-t-1-reader",
        "kubectl -n ns delete pod narsor-t-1-reader --grace-period=0 --force",
    );
    let live = json!({"controller_id": "ctl-a", "lease_epoch": 1, "lease_expires_at": at(), "last_heartbeat_at": at(), "freshness": "live"});
    let stale = json!({"controller_id": "ctl-a", "lease_epoch": 1, "lease_expires_at": at(), "last_heartbeat_at": at() - Duration::minutes(10), "freshness": "stale"});
    let cases = [
        (
            "storage only",
            Some((
                "archive incomplete: permission denied",
                vec![storage.clone()],
            )),
            live.clone(),
            vec![
                "PVC narsor-t-1-storage",
                "kubectl -n ns delete pvc narsor-t-1-storage",
                "archive incomplete: permission denied",
            ],
        ),
        (
            "workload and storage",
            Some((
                "archive in progress: the workload and the storage still being deleted",
                vec![workload, storage],
            )),
            live.clone(),
            vec![
                "Pod narsor-t-1",
                "delete pod narsor-t-1 --grace-period=0 --force",
                "PVC narsor-t-1-storage",
            ],
        ),
        (
            "the reader only",
            Some(("archive waiting for the reader: node gone", vec![reader])),
            live.clone(),
            vec![
                "Pod narsor-t-1-reader",
                "archive waiting for the reader: node gone",
            ],
        ),
        (
            "nothing on record",
            None,
            live,
            vec!["controller has not reported what remains"],
        ),
        (
            "a stale controller",
            None,
            stale,
            vec!["controller ctl-a has not reported since", "10m ago"],
        ),
    ];
    for (name, report, controller, needles) in cases {
        let mut subject = task("t-1", "archiving", 1);
        subject.controller = Some(serde_json::from_value(controller).unwrap());
        if let Some((detail, remaining)) = report {
            subject.observation = Some(serde_json::from_value(json!({
                "observation": {"kind": "status"},
                "summary": {"workload_present": false, "storage_present": true, "runner_status": null,
                            "detail": detail, "remaining": remaining},
                "resource": null, "observed_at": at(), "received_at": at(), "freshness": "live"
            })).unwrap());
        }

        let text = narsor::cli::task_text::archiving_report_lines(&subject).join("\n");

        assert!(text.contains("t-1 is still archiving"), "{name}: {text}");
        assert!(
            text.contains("narsor-cli task archive t-1 --force"),
            "{name}: how to wait again: {text}"
        );
        for needle in needles {
            assert!(text.contains(needle), "{name}: {needle}: {text}");
        }
    }
}

#[test]
fn the_outcome_label_adds_the_forced_marker() {
    let cases = [
        (Some(outcome("stopped", None, true)), "stopped (forced)"),
        (
            Some(TaskOutcomeView {
                state: Some("review".into()),
                ..outcome("unfinished", None, true)
            }),
            "in review (forced)",
        ),
        (
            Some(outcome("terminal", Some("completed"), false)),
            "completed",
        ),
        (None, "unknown"),
    ];
    for (outcome, expected) in cases {
        assert_eq!(
            narsor::cli::task_text::outcome_label(outcome.as_ref()),
            expected
        );
    }
}

#[test]
fn an_archived_task_shows_its_outcome_in_show_and_list() {
    // Covers AE7 (CLI part).
    let mut subject = archived("t-9", "NAR-9 done", 1);
    subject.archived_run = Some(narsor_protocol::controller::ArchivedRunTotals {
        outcome: Some(outcome("stopped", None, true)),
        ..Default::default()
    });

    let show: Vec<String> = detail_lines(&subject, None, None)
        .into_iter()
        .map(|line| line.text)
        .collect();

    assert!(
        show.iter()
            .any(|line| line == "Outcome    stopped (forced)"),
        "{show:#?}"
    );
    assert!(
        list_line(&subject).ends_with("· stopped (forced)"),
        "{}",
        list_line(&subject)
    );
}
