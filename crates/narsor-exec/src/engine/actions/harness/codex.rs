//! The `codex` harness — Codex CLI's non-interactive JSONL entry point.
//!
//! Narsor deliberately uses `exec`, never the interactive TUI.  The CLI owns
//! its operator-provided authentication and profile; this adapter only fixes
//! the non-interactive approval and sandbox boundary for an action.
//!
//! # Prompt and context files
//!
//! The prompt is the last argument up to
//! [`cli::LONGEST_PROMPT_ARGUMENT`]; a longer one is replaced by `-`, which
//! makes `codex exec` (and `codex exec resume <id>`) read it from stdin
//! (recorded in `tests/fixtures/codex/`). Context files need no flag: both
//! sandboxes let the agent read the whole disk, and `--add-dir` would make
//! the directory writable.

use futures::future::BoxFuture;
use serde_json::Value;

use super::cli::{self, CommandLine};
use super::request::RunStarted;
use super::{
    model_for_tier, not_classified, reject_option_like, resolve_read_only_path, string_parameter,
    tail, AgentRequest, AgentRunEnding, HarnessAdapter, HarnessRun, HarnessStreamParser,
    RunObservers,
};
use crate::domain::ActionError;
use crate::domain::WorkspaceAccess;
use crate::engine::actions::answer::AnswerShape;
use narsor_protocol::chat::ChatElement;

/// The `harness:` value this adapter answers to.
pub use narsor_protocol::harness::CODEX;

/// The binary the adapter runs unless configured with another program.
pub const DEFAULT_PROGRAM: &str = "codex";

const FAILURE_DETAIL_BYTES: usize = 2 * 1024;
const APPROVAL_POLICY: &str = "never";

/// Adapter for the Codex CLI.
#[derive(Debug, Clone)]
pub struct CodexAdapter {
    program: String,
}

impl CodexAdapter {
    /// An adapter running `codex` from `PATH`.
    pub fn new() -> Self {
        Self {
            program: DEFAULT_PROGRAM.to_string(),
        }
    }

    /// An adapter running `program` instead — useful for an operator wrapper
    /// and for the deterministic harness fixture in tests.
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

impl CodexAdapter {
    /// The command line of `request`, without the prompt, and the model and
    /// effort it runs with.
    fn command_line(
        &self,
        request: &AgentRequest,
    ) -> Result<(CommandLine, RunStarted), ActionError> {
        validate_parameters(request)?;
        let sandbox = sandbox(request)?;
        let mut started = RunStarted::default();
        let mut common = Vec::new();

        if let Some(tier) = &request.model {
            let model = model_for_tier(self, tier)?;
            reject_option_like(&model, "model", CODEX)?;
            common.extend(["--model".to_string(), model.clone()]);
            started.model = Some(model);
        }
        if let Some(effort) = &request.effort {
            reject_option_like(effort, "effort", CODEX)?;
            // Codex names its strongest level `xhigh`.
            let level = if effort == "max" { "xhigh" } else { effort };
            common.extend([
                "-c".to_string(),
                format!("model_reasoning_effort=\"{level}\""),
            ]);
            started.effort = Some(level.to_string());
        }
        if let Some(sandbox) = sandbox {
            common.extend(["--sandbox".to_string(), sandbox]);
        }
        // The sandbox makes only the working directory and these writable,
        // so a read-only repository outside it is protected by the sandbox.
        // A read-only repository that is the working directory (`root: "."`)
        // is writable to the sandbox and is protected by the prompt only.
        for dir in request.outside_working_dir(&request.writable_dirs) {
            common.extend(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
        }
        common.extend([
            "--config".to_string(),
            format!("approval_policy={APPROVAL_POLICY}"),
        ]);
        // Residual risk: codex takes MCP servers only through inline `-c`
        // values, so a token in the server's env stays in argv, where other
        // processes of the host can read it. It lives for one chat turn and
        // one task only, and is revoked when the turn ends.
        for server in request.mcp_servers.iter().flatten() {
            common.extend(mcp_server_options(server)?);
        }

        // These are intentionally separate grammars.  In particular `resume`
        // is a subcommand, not a fresh-run option, and `--json` belongs to the
        // exec invocation before that subcommand.
        let mut args = vec!["exec".to_string()];
        args.extend(common);
        args.push("--json".to_string());
        if let Some(session) = &request.resume_session {
            reject_option_like(session, "resume_session", CODEX)?;
            args.extend(["resume".to_string(), session.to_string()]);
        }

        let mut command = CommandLine::new(&self.program, args);
        command.stdin_marker = Some("-");
        Ok((command, started))
    }
}

impl Default for CodexAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl HarnessAdapter for CodexAdapter {
    fn model_tiers(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("small", "gpt-5.1-codex-mini"),
            ("medium", "gpt-5.1-codex"),
            ("large", "gpt-5.1-codex-max"),
            ("max", "gpt-5.2-codex"),
        ]
    }

    fn supports_effort(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        CODEX
    }

    fn program(&self) -> &str {
        &self.program
    }

    fn run<'a>(
        &'a self,
        request: &'a AgentRequest,
        observers: RunObservers<'a>,
    ) -> BoxFuture<'a, Result<AgentRunEnding, ActionError>> {
        Box::pin(async move {
            let (command, started) = self.command_line(request)?;
            let parser = self.stream_parser(request.answer_shape);
            cli::run(
                CODEX,
                command,
                started,
                message(request),
                request,
                parser,
                &observers,
            )
            .await
        })
    }

    fn stream_parser(&self, _shape: AnswerShape) -> Box<dyn HarnessStreamParser> {
        Box::new(CodexStreamParser::default())
    }
}

/// A TOML basic string. JSON's escapes are valid TOML ones.
fn toml_string(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}

/// The `-c` options that configure one MCP server of the run
/// (`mcp_servers.<name>.command`, `.args`, `.env`).
fn mcp_server_options(server: &super::request::McpServer) -> Result<Vec<String>, ActionError> {
    let bare = !server.name.is_empty()
        && server
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !bare {
        return Err(ActionError {
            message: format!("the MCP server name '{}' is not a plain name", server.name),
            error_type: Some("invalid_parameter".to_string()),
            details: Some(serde_json::json!({ "harness": CODEX, "parameter": "mcp_servers" })),
        });
    }
    let prefix = format!("mcp_servers.{}", server.name);
    let args = server
        .args
        .iter()
        .map(|arg| toml_string(arg))
        .collect::<Vec<_>>()
        .join(",");
    let env = server
        .env
        .iter()
        .map(|(key, value)| format!("{}={}", toml_string(key), toml_string(value)))
        .collect::<Vec<_>>()
        .join(",");
    let mut options = vec![
        "-c".to_string(),
        format!("{prefix}.command={}", toml_string(&server.command)),
        "-c".to_string(),
        format!("{prefix}.args=[{args}]"),
    ];
    if !server.env.is_empty() {
        options.extend(["-c".to_string(), format!("{prefix}.env={{{env}}}")]);
    }
    Ok(options)
}

fn validate_parameters(request: &AgentRequest) -> Result<(), ActionError> {
    for key in request.parameters.keys() {
        if matches!(key.as_str(), "approval_policy" | "resume_session") {
            continue;
        }
        return Err(ActionError {
            message: format!("parameter '{key}' is not supported by harness '{CODEX}'"),
            error_type: Some("invalid_parameter".to_string()),
            details: Some(serde_json::json!({ "harness": CODEX, "parameter": key })),
        });
    }
    if let Some(policy) = string_parameter(&request.parameters, "approval_policy", CODEX)? {
        if policy != APPROVAL_POLICY {
            return Err(ActionError {
                message: format!(
                    "codex approval_policy must be '{APPROVAL_POLICY}', got '{policy}'"
                ),
                error_type: Some("unsafe_harness_argument".to_string()),
                details: Some(
                    serde_json::json!({ "harness": CODEX, "parameter": "approval_policy" }),
                ),
            });
        }
    }
    Ok(())
}

fn sandbox(request: &AgentRequest) -> Result<Option<String>, ActionError> {
    if request.parameters.contains_key("sandbox") {
        return Err(ActionError {
            message: "parameter 'sandbox' is no longer supported for harness 'codex'; use workflow-level 'workspace_access'".to_string(),
            error_type: Some("invalid_parameter".to_string()),
            details: Some(serde_json::json!({ "harness": CODEX, "parameter": "sandbox" })),
        });
    }
    Ok(request.workspace_access.map(|access| {
        match access {
            WorkspaceAccess::ReadWrite => "workspace-write",
            WorkspaceAccess::ReadOnly => "read-only",
        }
        .to_string()
    }))
}

/// Codex's `--add-dir` grants workspace access, so it must not be used for
/// Narsor `read_only_paths`.  Name those paths in the prompt instead.
fn message(request: &AgentRequest) -> String {
    if request.read_only_paths.is_empty() {
        return request.prompt.to_string();
    }
    let paths = request
        .read_only_paths
        .iter()
        .map(|path| {
            format!(
                "- {}",
                resolve_read_only_path(&request.working_dir, path).display()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}\n\nThese directories are readable but must not be modified:\n{paths}",
        request.prompt
    )
}

/// Distills Codex JSONL while retaining the strict terminal success contract.
#[derive(Debug, Default)]
struct CodexStreamParser {
    thread_id: Option<String>,
    agent_message: Option<String>,
    completed_after_message: bool,
    terminal_failure: Option<String>,
    malformed_json: bool,
}

impl CodexStreamParser {
    /// Folds one stdout line into what [`HarnessStreamParser::finish`]
    /// needs; lines that carry none of it are ignored.
    fn accumulate(&mut self, line: &[u8]) {
        let Ok(text) = std::str::from_utf8(line) else {
            self.malformed_json = true;
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(text.trim()) else {
            self.malformed_json = true;
            return;
        };
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "thread.started" => {
                if let Some(id) = value.get("thread_id").and_then(Value::as_str) {
                    self.thread_id = Some(id.to_string());
                }
            }
            "item.completed" => {
                let Some(item) = value.get("item") else {
                    return;
                };
                if item.get("type").and_then(Value::as_str) == Some("agent_message") {
                    if let Some(text) = item
                        .get("text")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("content").and_then(Value::as_str))
                    {
                        self.agent_message = Some(text.to_string());
                    }
                }
            }
            "turn.completed" => self.completed_after_message = self.agent_message.is_some(),
            "turn.failed" | "error" => self.terminal_failure = Some(error_text(&value)),
            _ => {}
        }
    }
}

impl HarnessStreamParser for CodexStreamParser {
    fn session_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    /// codex output is not classified yet (R15): every line is one
    /// unclassified element.
    fn on_stdout_line(&mut self, line: &[u8]) -> Vec<ChatElement> {
        self.accumulate(line);
        not_classified()
    }

    fn finish(self: Box<Self>, exit_code: i32, stderr_tail: &str) -> HarnessRun {
        let failure = if exit_code != 0 {
            Some(format!(
                "codex exited with code {exit_code}: {}",
                tail(stderr_tail, FAILURE_DETAIL_BYTES)
            ))
        } else if let Some(error) = self.terminal_failure {
            Some(format!(
                "codex reported a terminal error: {}",
                tail(&error, FAILURE_DETAIL_BYTES)
            ))
        } else if self.malformed_json {
            Some("codex emitted invalid JSONL".to_string())
        } else if self.thread_id.is_none() {
            Some("codex stream ended without thread.started and thread_id".to_string())
        } else if self.agent_message.is_none() {
            Some("codex stream ended without a completed agent_message".to_string())
        } else if !self.completed_after_message {
            Some("codex stream ended without turn.completed after agent_message".to_string())
        } else {
            None
        };
        HarnessRun {
            text: self.agent_message.unwrap_or_default(),
            reply: None,
            session_id: self.thread_id,
            failure,
            structured_output: None,
            permission_denials: Vec::new(),
            usage_limit_stop: None,
        }
    }
}

fn error_text(value: &Value) -> String {
    value
        .get("error")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
        })
        .or_else(|| value.get("message").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::actions::agent::run_reply;
    use crate::engine::actions::answer::AnswerShape;

    #[test]
    fn the_reply_is_the_final_message_without_the_contract() {
        let mut parser: Box<dyn HarnessStreamParser> = Box::new(CodexStreamParser::default());
        let message = "P1: validate the request body.\n\n{\"choice\":\"findings\"}";
        for line in [
            serde_json::json!({ "type": "thread.started", "thread_id": "thread-1" }),
            serde_json::json!({
                "type": "item.completed",
                "item": { "type": "agent_message", "text": message },
            }),
            serde_json::json!({ "type": "turn.completed" }),
        ] {
            parser.on_stdout_line(line.to_string().as_bytes());
        }
        let run = parser.finish(0, "");

        assert_eq!(run.failure, None);
        assert_eq!(
            run_reply(&run, AnswerShape::Choice).as_deref(),
            Some("P1: validate the request body.")
        );
    }
}
