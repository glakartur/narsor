//! The lines `narsor conversation` and `narsor task conversation` print for a
//! conversation entry (`narsor::cli::commands::conversation_entry_lines`):
//! one line per chat element, with the same label and summary the TUI shows.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use chrono::{TimeZone, Utc};
use serde_json::json;

use narsor::cli::commands::conversation_entry_lines;
use narsor::tui::conversation::classify;
use narsor_protocol::api::{ConversationEntryDto, ConversationEntrySource};
use narsor_protocol::chat::{
    prompt_header_label, ChatElement, PromptAuthor, PromptPurpose, SubagentRef, ToolResultStatus,
    UnclassifiedReason,
};

fn entry(
    source: ConversationEntrySource,
    raw: &[u8],
    elements: Vec<ChatElement>,
) -> ConversationEntryDto {
    ConversationEntryDto {
        entry_number: 7,
        timestamp: Utc.with_ymd_and_hms(2026, 10, 16, 12, 0, 0).unwrap(),
        source,
        raw_base64: BASE64.encode(raw),
        elements,
        subagent: None,
    }
}

fn bash_call() -> ChatElement {
    ChatElement::ToolCall {
        call_id: Some("toolu_1".to_string()),
        tool: "Bash".to_string(),
        summary: "cargo test".to_string(),
        input: json!({"command": "cargo test"}),
    }
}

#[test]
fn a_bash_call_prints_the_tool_label_and_its_command() {
    let lines = conversation_entry_lines(&entry(
        ConversationEntrySource::Stdout,
        b"{}",
        vec![bash_call()],
    ));

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("tool"), "{}", lines[0]);
    assert!(lines[0].contains("Bash cargo test"), "{}", lines[0]);
}

#[test]
fn every_element_of_one_entry_gets_its_own_line_in_order() {
    let lines = conversation_entry_lines(&entry(
        ConversationEntrySource::Stdout,
        b"{}",
        vec![
            ChatElement::AgentText {
                text: "Running the tests.".to_string(),
            },
            bash_call(),
            ChatElement::ToolResult {
                call_id: Some("toolu_1".to_string()),
                tool: Some("Bash".to_string()),
                call_summary: Some("cargo test".to_string()),
                status: ToolResultStatus::Error,
                content: "1 failed".to_string(),
                truncated: false,
            },
        ],
    ));

    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].contains("Running the tests."), "{}", lines[0]);
    assert!(lines[1].contains("Bash cargo test"), "{}", lines[1]);
    assert!(lines[2].contains("error"), "{}", lines[2]);
    assert!(lines.iter().all(|line| line.starts_with("    7  ")));
}

#[test]
fn an_unrecognized_element_prints_as_unclassified() {
    let element: ChatElement =
        serde_json::from_value(json!({"kind": "future_thing", "x": 1})).unwrap();
    let lines = conversation_entry_lines(&entry(
        ConversationEntrySource::Stdout,
        b"{}",
        vec![element],
    ));

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("unclassified"), "{}", lines[0]);
}

#[test]
fn an_unclassified_harness_line_prints_its_reason_and_its_content() {
    let raw = br#"{"type":"text","part":{"text":"opencode says hi"}}"#;
    let lines = conversation_entry_lines(&entry(
        ConversationEntrySource::Stdout,
        raw,
        vec![ChatElement::Unclassified {
            reason: UnclassifiedReason::HarnessNotClassified,
        }],
    ));

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].ends_with(&format!(
            "harness output not classified: {}",
            std::str::from_utf8(raw).unwrap()
        )),
        "{}",
        lines[0]
    );
}

#[test]
fn a_long_unclassified_line_is_cut_and_stays_one_line() {
    let raw = format!("start\n\x1b[31m{}end", "x".repeat(10_000));
    let lines = conversation_entry_lines(&entry(
        ConversationEntrySource::Stderr,
        raw.as_bytes(),
        vec![ChatElement::Unclassified {
            reason: UnclassifiedReason::InvalidJson,
        }],
    ));

    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert!(line.contains("not valid JSON: start "), "{line}");
    assert!(!line.contains('\n') && !line.contains('\u{1b}'), "{line}");
    assert!(line.ends_with('…'), "{line}");
    assert!(!line.contains("end"), "{line}");
    assert!(line.len() < 4 * 1024 + 200, "{} bytes", line.len());
}

#[test]
fn a_narsor_entry_prints_its_own_text_once() {
    let raw = br#"{"event":"prompt","prompt":"do the thing"}"#;
    let lines = conversation_entry_lines(&entry(
        ConversationEntrySource::Narsor,
        raw,
        vec![ChatElement::Prompt {
            text: "do the thing".to_string(),
            resumed_session: None,
            purpose: PromptPurpose::Step,
            author: None,
        }],
    ));

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("sent"), "{}", lines[0]);
    assert!(
        lines[0].contains(std::str::from_utf8(raw).unwrap()),
        "{}",
        lines[0]
    );
}

#[test]
fn a_narsor_prompt_line_carries_the_label_of_its_author() {
    let cases = [
        (Some(PromptAuthor::Engine), "[NARSOR] "),
        (Some(PromptAuthor::EngineUser), "[NARSOR (user content)] "),
        (Some(PromptAuthor::Conductor), "[CONDUCTOR] "),
        (Some(PromptAuthor::User), "[USER] "),
        (None, "[NARSOR] "),
    ];
    for (author, label) in cases {
        let lines = conversation_entry_lines(&entry(
            ConversationEntrySource::Narsor,
            b"{}",
            vec![ChatElement::Prompt {
                text: "go".to_string(),
                resumed_session: None,
                purpose: PromptPurpose::Step,
                author,
            }],
        ));

        assert!(lines[0].contains(label), "{author:?}: {}", lines[0]);
        assert_eq!(label, format!("[{}] ", prompt_header_label(author)));
        assert!(!lines[0].contains('\x1b'), "{}", lines[0]);
    }
}

#[test]
fn the_cli_and_the_tui_agree_on_label_and_summary() {
    let entry = entry(ConversationEntrySource::Stdout, b"{}", vec![bash_call()]);
    let line = &conversation_entry_lines(&entry)[0];
    let event = &classify(&entry)[0];

    assert!(line.contains(event.kind.label()), "{line}");
    assert!(line.contains(&event.summary), "{line}");
}

#[test]
fn a_subagent_line_has_its_name_and_an_indent_and_a_main_agent_line_does_not() {
    let main = conversation_entry_lines(&entry(
        ConversationEntrySource::Stdout,
        b"{}",
        vec![bash_call()],
    ));
    let mut by_subagent = entry(ConversationEntrySource::Stdout, b"{}", vec![bash_call()]);
    by_subagent.subagent = Some(SubagentRef {
        id: "toolu_task".to_string(),
        name: "Check the build".to_string(),
    });
    let lines = conversation_entry_lines(&by_subagent);

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("      7  "), "{}", lines[0]);
    assert!(
        lines[0].contains("↳ [Check the build] Bash cargo test"),
        "{}",
        lines[0]
    );
    assert!(main[0].starts_with("    7  "), "{}", main[0]);
    assert!(!main[0].contains('↳'), "{}", main[0]);
}

#[test]
fn a_subagent_name_with_control_characters_stays_on_one_line() {
    let mut by_subagent = entry(ConversationEntrySource::Stdout, b"{}", vec![bash_call()]);
    by_subagent.subagent = Some(SubagentRef {
        id: "toolu_task".to_string(),
        name: "Check\nthe\u{1b}[31m build".to_string(),
    });
    let lines = conversation_entry_lines(&by_subagent);

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        !lines[0].contains('\u{1b}') && !lines[0].contains('\n'),
        "{lines:?}"
    );
}
