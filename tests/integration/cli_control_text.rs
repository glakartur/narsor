//! The text `narsor task workflows|validate|capabilities|repo` print
//! (`narsor::cli::control_text`), the text of `narsor-cli usage`, the text
//! of `narsor-cli queue …` (`narsor::cli::queue_text`).

use chrono::{DateTime, TimeZone, Utc};
use narsor::cli::control_text::{
    capabilities_lines, repository_row, usage_lines, validation_lines, workflow_lines, NO_USAGE,
};
use narsor::cli::queue_text::{queue_list_output, queue_show_output};
use narsor_engine::controller_protocol::{
    ValidateWorkflowResponse, WorkflowInputView, WorkflowSource,
};
use narsor_engine::domain::ParamType;
use narsor_protocol::controller::{
    CatalogProblemView, HarnessUsageResponse, HarnessUsageView, ObserverQueueListResponse,
    ObserverQueueSummary, ObserverQueueView, QueueAutomationView, QueueEntryAutomationView,
    QueueEntryErrorView, QueueEntryView, UsageLimit, UsageStatus,
};
use serde_json::json;

use crate::task_app_support;
use task_app_support::{capabilities, catalogue_workflow, repository, workflow_input};

fn input(name: &str, kind: ParamType, required: bool) -> WorkflowInputView {
    workflow_input(name, kind, required, None)
}

fn texts(lines: Vec<narsor::cli::task_text::ToneLine>) -> Vec<String> {
    lines.into_iter().map(|line| line.text).collect()
}

#[test]
fn a_workflow_of_the_catalogue_shows_source_description_and_inputs() {
    let mut workflow = catalogue_workflow(
        "implement-feature",
        "Builds a feature.",
        vec![input("ticket", ParamType::String, true)],
    );
    workflow.overrides = true;
    let text = texts(workflow_lines(&workflow));
    assert_eq!(
        text[0],
        "implement-feature v1  [built-in]  (hides another copy of the same name)"
    );
    assert_eq!(text[1], "    Builds a feature.");
    assert_eq!(text[2], "    input ticket: String required");

    let mut broken = catalogue_workflow("broken", "x", Vec::new());
    broken.valid = false;
    broken.source = WorkflowSource::Catalog;
    broken.violations = vec!["state 'a' leads nowhere".into()];
    let text = texts(workflow_lines(&broken));
    assert!(text[0].ends_with("[catalogue]  INVALID"), "{text:?}");
    assert!(text.iter().any(|line| line.contains("leads nowhere")));
}

#[test]
fn a_verdict_lists_every_violation_or_the_definition() {
    let invalid = ValidateWorkflowResponse {
        valid: false,
        name: None,
        version: None,
        state_count: 0,
        initial_state: None,
        inputs: Vec::new(),
        workspaces: Vec::new(),
        violations: vec!["first".into(), "second".into()],
    };
    assert_eq!(
        texts(validation_lines(&invalid)),
        ["Invalid — 2 violation(s):", "  - first", "  - second"]
    );
    let valid = ValidateWorkflowResponse {
        valid: true,
        name: Some("greet".into()),
        version: Some(2),
        state_count: 2,
        initial_state: Some("start".into()),
        inputs: vec![input("who", ParamType::String, true)],
        workspaces: Vec::new(),
        violations: Vec::new(),
    };
    let text = texts(validation_lines(&valid));
    assert_eq!(text[0], "Valid: greet v2");
    assert_eq!(text[1], "    input who: String required");
}

#[test]
fn capabilities_say_what_the_server_offers() {
    let text = texts(capabilities_lines(&capabilities(false)));
    assert_eq!(text[0], "Connection:             staging");
    assert_eq!(text[1], "Local repository paths: no");
    let local = texts(capabilities_lines(&capabilities(true)));
    assert_eq!(local[1], "Local repository paths: yes");
}

#[test]
fn a_repository_row_matches_the_local_listing() {
    let row = repository_row(&repository("api", "https://example.com/api.git"));
    assert!(row.starts_with("api "), "{row}");
    assert!(row.contains("github") && row.contains("main"), "{row}");
    assert!(row.ends_with("https://example.com/api.git"), "{row}");
}

#[test]
fn what_a_server_sends_never_reaches_a_terminal_as_control_sequences() {
    let hostile = "x\u{1b}]0;pwned\u{7}y\u{202e}z";
    let clean = |text: &str| !text.contains('\u{1b}') && !text.contains('\u{202e}');
    let mut workflow = catalogue_workflow(
        hostile,
        hostile,
        vec![input(hostile, ParamType::String, true)],
    );
    workflow.violations = vec![hostile.into()];
    for line in workflow_lines(&workflow) {
        assert!(clean(&line.text), "{:?}", line.text);
    }
    assert!(clean(&repository_row(&repository(hostile, hostile))));
}

// ---------------------------------------------------------------------------
// `narsor-cli usage` (U9)
// ---------------------------------------------------------------------------

fn usage_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 31, 14, 2, 0).unwrap()
}

fn limit(
    window: &str,
    utilization: f64,
    resets_at: DateTime<Utc>,
    status: Option<UsageStatus>,
) -> UsageLimit {
    UsageLimit {
        window: window.to_string(),
        utilization,
        resets_at,
        status,
    }
}

fn harness_usage(harness: &str, limits: Vec<UsageLimit>) -> HarnessUsageView {
    HarnessUsageView {
        harness: harness.to_string(),
        observed_at: usage_now(),
        received_at: usage_now(),
        limits,
    }
}

fn claude_usage() -> HarnessUsageView {
    harness_usage(
        "claude-code",
        vec![
            limit(
                "5h",
                0.01,
                Utc.with_ymd_and_hms(2026, 10, 31, 18, 12, 0).unwrap(),
                Some(UsageStatus::Allowed),
            ),
            limit(
                "7d",
                0.9,
                Utc.with_ymd_and_hms(2026, 11, 2, 17, 2, 0).unwrap(),
                Some(UsageStatus::AllowedWarning),
            ),
        ],
    )
}

fn usage_texts(response: &HarnessUsageResponse) -> Vec<String> {
    texts(usage_lines(response, usage_now(), &Utc))
}

#[test]
fn usage_prints_a_block_per_harness_with_aligned_limit_rows() {
    let response = HarnessUsageResponse {
        harnesses: vec![claude_usage()],
    };
    assert_eq!(
        usage_texts(&response),
        vec![
            "Claude Code (claude-code), reported 2026-10-31 14:02",
            "  5h    1%  allowed   resets 2026-10-31 18:12  (in 4h10m)",
            "  7d   90%  warning   resets 2026-11-02 17:02  (in 2d3h)",
        ]
    );
}

#[test]
fn usage_blocks_are_kept_apart_by_an_empty_line_and_a_missing_status_is_a_dash() {
    let resets = Utc.with_ymd_and_hms(2026, 10, 31, 14, 47, 0).unwrap();
    let response = HarnessUsageResponse {
        harnesses: vec![
            claude_usage(),
            harness_usage(
                "codex",
                vec![
                    limit("90m", 1.0, resets, Some(UsageStatus::Rejected)),
                    limit("7d", 0.3, resets, None),
                ],
            ),
        ],
    };
    let lines = usage_texts(&response);
    assert_eq!(lines[3], "");
    assert_eq!(
        &lines[4..],
        [
            "Codex (codex), reported 2026-10-31 14:02",
            "  90m  100%  rejected  resets 2026-10-31 14:47  (in 45m)",
            "  7d    30%  -         resets 2026-10-31 14:47  (in 45m)",
        ]
    );
}

#[test]
fn usage_without_a_harness_says_there_is_no_data() {
    assert_eq!(
        usage_texts(&HarnessUsageResponse::default()),
        vec![NO_USAGE.to_string()]
    );
    assert_eq!(NO_USAGE, "No usage limit data.");
}

#[test]
fn usage_text_from_the_server_carries_no_control_characters() {
    let mut view = claude_usage();
    view.harness = "claude\u{1b}[2J-code\u{202e}".to_string();
    view.limits[0].window = "5\u{1b}]8;;x\u{7}h".to_string();
    let lines = usage_texts(&HarnessUsageResponse {
        harnesses: vec![view],
    });
    for line in &lines {
        assert!(
            !line.contains('\u{1b}') && !line.contains('\u{202e}') && !line.contains('\u{7}'),
            "{line:?}"
        );
    }
    assert!(lines[0].contains("claude[2J-code"), "{lines:?}");
}

// ---------------------------------------------------------------------------
// `narsor-cli queue …` (U9)
// ---------------------------------------------------------------------------

fn queue_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap()
}

/// The automation `name` of a queue, active, with a `check` script.
fn queue_automation(name: &str) -> QueueAutomationView {
    serde_json::from_value(json!({
        "automation": name,
        "description": "Answers when the label is gone",
        "scripts": ["in", "check", "out"],
        "state": "active",
        "next_run_at": queue_now() + chrono::Duration::minutes(3),
        "consecutive_failures": 0,
    }))
    .unwrap()
}

fn review_entry(automations: Vec<QueueEntryAutomationView>) -> QueueEntryView {
    QueueEntryView {
        entry_id: "entry-1".into(),
        task_id: "task-1".into(),
        step: "review_work".into(),
        episode: "input-3".into(),
        started_at: queue_now() - chrono::Duration::minutes(25),
        params: [
            ("label".to_string(), "w CR".to_string()),
            (
                "mr_url".to_string(),
                "https://gitlab/a/-/merge_requests/17".to_string(),
            ),
        ]
        .into(),
        automations,
        gate_phase: None,
    }
}

fn summary(
    queue: &str,
    automations: &[&str],
    entries: u32,
    problem: Option<&str>,
) -> ObserverQueueSummary {
    ObserverQueueSummary {
        queue: queue.into(),
        mode: problem.is_none().then(|| "on_episodes".to_string()),
        interval_secs: None,
        cron: problem.is_none().then(|| "*/5 * * * *".to_string()),
        automations: automations.iter().map(|name| name.to_string()).collect(),
        entries,
        problem: problem.map(str::to_string),
    }
}

#[test]
fn queue_list_shows_each_queue_and_the_files_that_did_not_load() {
    // AE8: the bad file is listed with its problem, the others normally.
    let listing = ObserverQueueListResponse {
        queues: vec![
            summary(
                "broken",
                &[],
                0,
                Some("automation 'missing' is not in the catalogue"),
            ),
            summary("mr-review", &["gitlab-mr-label"], 13, None),
        ],
        problems: vec![CatalogProblemView {
            file: "queues/broken.yaml".into(),
            reason: "automation 'missing' is not in the catalogue".into(),
        }],
    };

    let text = queue_list_output(&listing);

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        [
            "QUEUE                    MODE         SCHEDULE                     ENTRIES  AUTOMATIONS",
            "broken                   -            -                                  0  ! automation 'missing' is not in the catalogue",
            "mr-review                on_episodes  cron '*/5 * * * *' (UTC)          13  gitlab-mr-label",
            "Catalogue files that cannot be used:",
            "  queues/broken.yaml: automation 'missing' is not in the catalogue",
        ]
    );
    assert!(queue_list_output(&ObserverQueueListResponse::default()).starts_with("No queues."));
}

#[test]
fn queue_show_says_how_each_automation_processed_each_entry() {
    let mut stopped = queue_automation("gitlab-ci");
    stopped.state = "error".into();
    let view = ObserverQueueView {
        queue: "mr-review".into(),
        mode: Some("on_episodes".into()),
        interval_secs: None,
        cron: Some("*/5 * * * *".into()),
        automations: vec![queue_automation("gitlab-mr-label"), stopped],
        entries: vec![review_entry(vec![
            QueueEntryAutomationView {
                automation: "gitlab-ci".into(),
                running: true,
                last_run_at: None,
                last_error: None,
            },
            QueueEntryAutomationView {
                automation: "gitlab-mr-label".into(),
                running: false,
                last_run_at: Some(queue_now() - chrono::Duration::minutes(2)),
                last_error: Some(QueueEntryErrorView {
                    run_id: "mr-review~gitlab-mr-label~7".into(),
                    status: "failed".into(),
                    finished_at: queue_now() - chrono::Duration::minutes(2),
                    exit_code: Some(3),
                    error: "the script exited with code 3".into(),
                }),
            },
        ])],
        problems: Vec::new(),
    };

    let text = queue_show_output(&view, queue_now(), false);

    assert!(
        text.starts_with("Queue: mr-review\nMode: on_episodes"),
        "{text}"
    );
    assert!(
        text.contains("Schedule: cron '*/5 * * * *' (UTC)"),
        "{text}"
    );
    assert!(
        text.contains("  gitlab-mr-label (in, check, out): active\n"),
        "{text}"
    );
    assert!(text.contains("    next in 3m"), "{text}");
    assert_eq!(
        text.matches("runs again when its queue file, automation.yaml or check script changes")
            .count(),
        1,
        "only the stopped automation: {text}"
    );
    assert!(
        text.contains("  task-1                   review_work          input-3              25m\n"),
        "{text}"
    );
    assert!(
        text.contains("    params: label=w CR, mr_url=https://gitlab/a/-/merge_requests/17\n"),
        "{text}"
    );
    assert!(text.contains("    gitlab-ci: running\n"), "{text}");
    assert!(
        text.contains(
            "    gitlab-mr-label: last run 2m ago; last error: failed 2m ago, exit 3: the \
             script exited with code 3\n"
        ),
        "{text}"
    );
}

#[test]
fn queue_text_from_the_server_carries_no_control_characters() {
    let hostile = "x\u{1b}]0;pwned\u{7}y\u{202e}z";
    let mut entry = review_entry(vec![QueueEntryAutomationView {
        automation: hostile.into(),
        running: false,
        last_run_at: None,
        last_error: Some(QueueEntryErrorView {
            run_id: hostile.into(),
            status: hostile.into(),
            finished_at: queue_now(),
            exit_code: None,
            error: hostile.into(),
        }),
    }]);
    entry.task_id = hostile.into();
    entry.step = hostile.into();
    entry.episode = hostile.into();
    entry.params = [(hostile.to_string(), hostile.to_string())].into();
    let mut automation = queue_automation(hostile);
    automation.description = hostile.into();
    automation.errors = vec![run_error(
        4,
        Some(&format!("{hostile}\nsecond line")),
        Some(hostile),
    )];
    let view = ObserverQueueView {
        queue: hostile.into(),
        mode: Some(hostile.into()),
        interval_secs: None,
        cron: Some(hostile.into()),
        automations: vec![automation],
        entries: vec![entry],
        problems: vec![CatalogProblemView {
            file: hostile.into(),
            reason: hostile.into(),
        }],
    };
    let listing = ObserverQueueListResponse {
        queues: vec![summary(hostile, &[hostile], 1, Some(hostile))],
        problems: vec![CatalogProblemView {
            file: hostile.into(),
            reason: hostile.into(),
        }],
    };

    for text in [
        queue_show_output(&view, queue_now(), false),
        queue_show_output(&view, queue_now(), true),
        queue_list_output(&listing),
    ] {
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{7}') && !text.contains('\u{202e}'),
            "{text:?}"
        );
    }
    let with_errors = queue_show_output(&view, queue_now(), true);
    assert!(
        with_errors.contains("\n        second line\n"),
        "each line of the output is its own indented line: {with_errors}"
    );
}

/// The failed `check` run `sequence` of `gitlab-mr-label`, two minutes ago,
/// with the output given.
fn run_error(
    sequence: u64,
    stderr: Option<&str>,
    stdout: Option<&str>,
) -> narsor_protocol::controller::ObserverRunErrorView {
    serde_json::from_value(json!({
        "run_id": format!("mr-review~gitlab-mr-label~{sequence}"),
        "sequence": sequence,
        "phase": "check",
        "status": "failed",
        "claimed_at": queue_now() - chrono::Duration::minutes(3),
        "finished_at": queue_now() - chrono::Duration::minutes(2),
        "exit_code": 3,
        "error": "the script exited with code 3",
        "stderr": stderr,
        "stdout": stdout,
    }))
    .unwrap()
}

#[test]
fn queue_show_with_errors_prints_the_output_under_each_error() {
    let mut automation = queue_automation("gitlab-mr-label");
    automation.errors = vec![
        run_error(
            5,
            Some("cannot reach gitlab\nretry later\nexit 3\n"),
            Some("{}"),
        ),
        run_error(4, None, Some("")),
    ];
    let view = ObserverQueueView {
        queue: "mr-review".into(),
        mode: Some("on_episodes".into()),
        interval_secs: Some(300),
        cron: None,
        automations: vec![automation],
        entries: Vec::new(),
        problems: Vec::new(),
    };

    let plain = queue_show_output(&view, queue_now(), false);
    let with_errors = queue_show_output(&view, queue_now(), true);

    let error_5 = "    error #5 check: failed 2m ago, exit 3: the script exited with code 3\n";
    let error_4 = "    error #4 check: failed 2m ago, exit 3: the script exited with code 3\n";
    assert!(
        with_errors.contains(&format!(
            "{error_5}      stderr:\n        cannot reach gitlab\n        retry later\n        \
             exit 3\n      stdout:\n        {{}}\n{error_4}      stderr: (empty)\n      \
             stdout: (empty)\n"
        )),
        "{with_errors}"
    );
    assert!(plain.contains(&format!("{error_5}{error_4}")), "{plain}");
    assert!(!plain.contains("stderr"), "{plain}");
}
