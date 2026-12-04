//! `narsor-runner conductor-tools`: the stdio MCP server of the conductor
//! (U5, R14).
//!
//! The harness starts this helper as an MCP server for one chat turn. It
//! takes no decision. It lists the six operations of
//! [`OperationName`] as tools, checks the shape of each call, and passes the
//! call to the runner's socket as one [`OperationRequest`]. The runner checks
//! the token and the state of the task, and answers with one
//! [`OperationReply`].
//!
//! # Protocol
//!
//! Newline-delimited JSON-RPC 2.0 on stdin and stdout: `initialize`,
//! `ping`, `tools/list` and `tools/call`. A notification gets no answer.
//! The library `rmcp` is not used: the workspace needs three methods only,
//! and the library would add a large tree of dependencies.
//!
//! # Results
//!
//! - A reply of the runner, a refusal included, is a normal tool result. The
//!   conductor reads the reason and goes on.
//! - A call that is not valid, or a socket that is missing or broken, is a
//!   tool result with `isError`. The helper never exits because of it.
//! - The helper ends when stdin ends. The process that starts it owns its
//!   process group, so no guard is needed here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use narsor_protocol::conductor_ops::{
    OperationName, OperationReply, OperationRequest, OperationStatus, CONDUCTOR_SOCKET_ENV,
    CONDUCTOR_TOKEN_ENV,
};
use serde_json::{json, Map, Value};

/// Untrusted text for an error message: without unsafe characters, short.
fn shown(text: &str) -> String {
    narsor_protocol::display::without_unsafe_chars(text)
        .chars()
        .take(40)
        .collect()
}
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::UnixStream;

/// The protocol version the helper answers with when the client names none.
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// The longest reply line the helper reads from the runner.
const REPLY_LIMIT: u64 = 8 << 20;

/// How long a call may wait for the runner. A clone or a push may take
/// many minutes; the runner stops a whole operation after 1.5 times
/// `DEFAULT_GIT_TIMEOUT` (30 minutes), so the helper waits a little longer.
const CALL_TIMEOUT: Duration = Duration::from_secs(35 * 60);

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Where a call of the conductor goes. The socket is the real one; the
/// tests give a fake.
pub trait OperationTransport {
    /// Sends one request and returns the runner's reply, or the text that
    /// says why the runner could not be reached.
    fn call(
        &self,
        request: &OperationRequest,
    ) -> impl std::future::Future<Output = Result<OperationReply, String>> + Send;
}

/// The runner's Unix socket and the token of the turn.
#[derive(Debug, Clone)]
pub struct SocketTransport {
    socket: Option<PathBuf>,
    token: String,
}

impl SocketTransport {
    /// Reads the socket path and the token from the environment.
    pub fn from_env() -> Self {
        Self {
            socket: std::env::var_os(CONDUCTOR_SOCKET_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            token: std::env::var(CONDUCTOR_TOKEN_ENV).unwrap_or_default(),
        }
    }

    /// A transport to `socket` with `token`.
    pub fn new(socket: impl Into<PathBuf>, token: impl Into<String>) -> Self {
        Self {
            socket: Some(socket.into()),
            token: token.into(),
        }
    }
}

impl OperationTransport for SocketTransport {
    async fn call(&self, request: &OperationRequest) -> Result<OperationReply, String> {
        let Some(socket) = &self.socket else {
            return Err(format!(
                "the operation socket is not configured ({CONDUCTOR_SOCKET_ENV} is not set); \
                 the operations are not available in this session"
            ));
        };
        let mut request = request.clone();
        request.token = self.token.clone();
        match tokio::time::timeout(CALL_TIMEOUT, exchange(socket, &request)).await {
            Ok(result) => result,
            Err(_) => Err(
                "the runner did not answer in time; the operation may not be done, \
                           check it with task_status"
                    .to_string(),
            ),
        }
    }
}

/// One request and one reply on one connection.
async fn exchange(socket: &Path, request: &OperationRequest) -> Result<OperationReply, String> {
    let unreachable = |error: std::io::Error| {
        format!(
            "the runner cannot be reached on its operation socket ({error}); \
             the operations are not available now"
        )
    };
    let mut stream = UnixStream::connect(socket).await.map_err(unreachable)?;
    let mut bytes = serde_json::to_vec(request).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    stream.write_all(&bytes).await.map_err(unreachable)?;
    let mut line = String::new();
    let read = BufReader::new(stream.take(REPLY_LIMIT))
        .read_line(&mut line)
        .await
        .map_err(unreachable)?;
    if read == 0 {
        return Err("the runner closed the connection without an answer; \
                    the operation may not be done, check it with task_status"
            .to_string());
    }
    serde_json::from_str(&line)
        .map_err(|error| format!("the runner's answer is not valid ({error})"))
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

fn string_property(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

/// The description and the input schema of one tool.
fn tool_definition(operation: OperationName) -> Value {
    let (description, schema) = match operation {
        OperationName::TaskStatus => (
            "Read the live state of the task. The reply holds: the runner's \
             state, the workflow state, the execution status and \
             queued_edits (variable edits that wait for the running step to \
             end, with shortened values). It does not hold the variables or \
             the step profiles: read them, and the step ids and variable \
             names, from definition.yaml, context.json and step-profile.json \
             in the readable part of the task. It changes nothing.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        OperationName::SetStepProfile => (
            "Set the model tier and the effort a step starts on. A profile \
             change applies from the next attempt of the step; an attempt \
             that runs now keeps its profile. Name the step by its id from \
             definition.yaml. Set at least one of model and effort.",
            json!({
                "type": "object",
                "properties": {
                    "step_id": string_property("The id of the step to profile."),
                    "model": string_property("The model tier, for example a tier name such as small, medium or large."),
                    "effort": string_property("The effort level.")
                },
                "required": ["step_id"],
                "additionalProperties": false
            }),
        ),
        OperationName::SetVariables => (
            "Set global variables of the task by their declared names. While \
             a step runs, the change is queued and applies when the step \
             ends; the result says if it was queued or applied. Only \
             declared variables can be set.",
            json!({
                "type": "object",
                "properties": {
                    "values": {
                        "type": "object",
                        "description": "The variables to set: name to new value.",
                        "minProperties": 1
                    }
                },
                "required": ["values"],
                "additionalProperties": false
            }),
        ),
        OperationName::RepoClone => (
            "Ask the runner to clone a repository of the workspace into your \
             own work directory, so you can read it and commit in it. The \
             runner does the work with its own git access. The clone is based \
             on the remote's default branch unless you name another branch. \
             An existing target directory is refused. A custom name must be the \
             repository's name or start with it and a dash (for app: app or \
             app-spike).",
            json!({
                "type": "object",
                "properties": {
                    "repository": string_property("The name of the workspace repository."),
                    "base_branch": string_property("The branch to base the clone on; the remote's default branch if you omit it."),
                    "name": string_property("The name of the clone directory, if the default is taken. It must be the repository's name, or start with it and a dash.")
                },
                "required": ["repository"],
                "additionalProperties": false
            }),
        ),
        OperationName::RepoPushBranch => (
            "Ask the runner to push a commit of your clone as a NEW branch of \
             the remote. The runner does the push. It never pushes to an \
             existing branch, to the default branch or to the task's branch: \
             such a push is refused. If no credentials exist, nothing is \
             pushed and the commit stays in your clone.",
            json!({
                "type": "object",
                "properties": {
                    "repository": string_property("The name of the clone, as repo_clone reported it."),
                    "branch": string_property("The name of the new branch.")
                },
                "required": ["repository", "branch"],
                "additionalProperties": false
            }),
        ),
        OperationName::RepoOpenMergeRequest => (
            "Ask the runner to open a merge request (or pull request) for a \
             branch you pushed with repo_push_branch. It targets the default \
             branch. Open one only when the operator asks. Without a token \
             for the provider, it is not opened.",
            json!({
                "type": "object",
                "properties": {
                    "repository": string_property("The name of the clone."),
                    "branch": string_property("The pushed branch."),
                    "title": string_property("The title of the merge request."),
                    "description": string_property("The text of the merge request.")
                },
                "required": ["repository", "branch", "title"],
                "additionalProperties": false
            }),
        ),
    };
    json!({
        "name": operation.as_str(),
        "description": description,
        "inputSchema": schema,
    })
}

/// The `tools/list` result.
fn tool_list() -> Value {
    json!({ "tools": OperationName::ALL.map(tool_definition) })
}

/// A non-empty string argument.
fn required_text(arguments: &Map<String, Value>, key: &str) -> Result<(), String> {
    match arguments.get(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(()),
        Some(Value::String(_)) => Err(format!("'{key}' must not be empty")),
        Some(_) => Err(format!("'{key}' must be a string")),
        None => Err(format!("'{key}' is required")),
    }
}

/// An optional string argument.
fn optional_text(arguments: &Map<String, Value>, key: &str) -> Result<(), String> {
    match arguments.get(key) {
        None | Some(Value::Null) | Some(Value::String(_)) => Ok(()),
        Some(_) => Err(format!("'{key}' must be a string")),
    }
}

/// Checks the shape of the arguments of one call. The runner checks the
/// meaning (names, state); this stops a call that cannot be right.
fn validate(operation: OperationName, arguments: &Map<String, Value>) -> Result<(), String> {
    let (required, optional): (&[&str], &[&str]) = match operation {
        OperationName::TaskStatus => (&[], &[]),
        OperationName::SetStepProfile => (&["step_id"], &["model", "effort"]),
        OperationName::SetVariables => (&["values"], &[]),
        OperationName::RepoClone => (&["repository"], &["base_branch", "name"]),
        OperationName::RepoPushBranch => (&["repository", "branch"], &[]),
        OperationName::RepoOpenMergeRequest => {
            (&["repository", "branch", "title"], &["description"])
        }
    };
    if let Some(unknown) = arguments
        .keys()
        .find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        let shown = shown(unknown);
        return Err(format!(
            "'{shown}' is not an argument of {}",
            operation.as_str()
        ));
    }
    for key in required {
        if operation == OperationName::SetVariables {
            match arguments.get(*key) {
                Some(Value::Object(values)) if !values.is_empty() => {}
                Some(Value::Object(_)) => return Err("'values' must not be empty".to_string()),
                Some(_) => return Err("'values' must be an object".to_string()),
                None => return Err("'values' is required".to_string()),
            }
        } else {
            required_text(arguments, key)?;
        }
    }
    for key in optional {
        optional_text(arguments, key)?;
    }
    if operation == OperationName::SetStepProfile
        && ["model", "effort"]
            .iter()
            .all(|key| matches!(arguments.get(*key), None | Some(Value::Null)))
    {
        return Err("set at least one of 'model' and 'effort'".to_string());
    }
    Ok(())
}

fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text.into() }], "isError": is_error })
}

/// The text of the runner's reply, as the conductor reads it.
fn reply_text(reply: &OperationReply) -> String {
    let status = match reply.status {
        OperationStatus::Applied => "applied",
        OperationStatus::Queued => "queued until the running step ends",
        OperationStatus::Refused => "refused",
    };
    let mut text = format!("{status}: {}", reply.message);
    if let Some(data) = &reply.data {
        text.push('\n');
        text.push_str(&serde_json::to_string_pretty(data).unwrap_or_else(|_| data.to_string()));
    }
    text
}

/// Runs one `tools/call`: the result, or a JSON-RPC error for a tool that
/// does not exist.
async fn call_tool<T: OperationTransport>(
    transport: &T,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let Some(operation) = OperationName::parse(name) else {
        let shown = shown(name);
        return Err((INVALID_PARAMS, format!("unknown tool '{shown}'")));
    };
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => {
            return Ok(text_result("the arguments must be an object", true));
        }
    };
    if let Err(problem) = validate(operation, &arguments) {
        return Ok(text_result(
            format!("{}: invalid arguments: {problem}", operation.as_str()),
            true,
        ));
    }
    let request = OperationRequest {
        token: String::new(),
        operation: operation.as_str().to_string(),
        arguments: Value::Object(arguments),
    };
    Ok(match transport.call(&request).await {
        // A refusal is an answer, not a failure of the tool.
        Ok(reply) => text_result(reply_text(&reply), false),
        Err(problem) => text_result(format!("{}: {problem}", operation.as_str()), true),
    })
}

// ---------------------------------------------------------------------------
// JSON-RPC
// ---------------------------------------------------------------------------

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

/// Answers one line. `None` for a notification, which gets no answer.
async fn handle_line<T: OperationTransport>(transport: &T, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => return Some(rpc_error(&Value::Null, PARSE_ERROR, error.to_string())),
    };
    let Some(object) = message.as_object() else {
        return Some(rpc_error(
            &Value::Null,
            INVALID_REQUEST,
            "not a JSON-RPC request",
        ));
    };
    let id = object.get("id").cloned();
    let method = object.get("method").and_then(Value::as_str);
    let (Some(id), Some(method)) = (id, method) else {
        // A notification, or a response of the client: nothing to answer.
        return None;
    };
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => rpc_result(
            &id,
            json!({
                "protocolVersion": params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_PROTOCOL_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "narsor-conductor-tools",
                    "version": narsor_protocol::VERSION,
                },
            }),
        ),
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => rpc_result(&id, tool_list()),
        "tools/call" => match call_tool(transport, &params).await {
            Ok(result) => rpc_result(&id, result),
            Err((code, message)) => rpc_error(&id, code, message),
        },
        other => {
            let shown = shown(other);
            rpc_error(
                &id,
                METHOD_NOT_FOUND,
                format!("method '{shown}' is not supported"),
            )
        }
    })
}

/// Serves MCP on `input` and `output` until `input` ends.
pub async fn serve<R, W, T>(input: R, mut output: W, transport: &T) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    T: OperationTransport,
{
    let mut lines = input.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(answer) = handle_line(transport, &line).await {
            let mut bytes = serde_json::to_vec(&answer).unwrap_or_default();
            bytes.push(b'\n');
            output.write_all(&bytes).await?;
            output.flush().await?;
        }
    }
    Ok(())
}

/// The entry point of the subcommand: serves on stdin and stdout, with the
/// socket and the token from the environment. Returns the exit code.
pub async fn run() -> i32 {
    let transport = SocketTransport::from_env();
    match serve(
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        &transport,
    )
    .await
    {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("conductor-tools: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::net::UnixListener;

    /// A transport that answers every call with one reply, and keeps the
    /// requests it got.
    struct Fake {
        reply: Result<OperationReply, String>,
        seen: Mutex<Vec<OperationRequest>>,
    }

    impl Fake {
        fn new(reply: Result<OperationReply, String>) -> Self {
            Self {
                reply,
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl OperationTransport for Fake {
        async fn call(&self, request: &OperationRequest) -> Result<OperationReply, String> {
            self.seen.lock().unwrap().push(request.clone());
            self.reply.clone()
        }
    }

    async fn talk<T: OperationTransport>(transport: &T, lines: &[Value]) -> Vec<Value> {
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let mut output = Vec::new();
        serve(input.as_bytes(), &mut output, transport)
            .await
            .unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn call(id: u64, name: &str, arguments: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } })
    }

    #[tokio::test]
    async fn lists_the_six_tools_and_forwards_a_call_with_its_reply() {
        let fake = Fake::new(Ok(OperationReply::applied(
            "step 'build' is profiled",
            None,
        )));
        let answers = talk(
            &fake,
            &[
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                        "params": { "protocolVersion": "2025-03-26" } }),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
                call(
                    3,
                    "set_step_profile",
                    json!({ "step_id": "build", "effort": "high" }),
                ),
            ],
        )
        .await;

        // The notification got no answer.
        assert_eq!(answers.len(), 3);
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-03-26");
        assert!(answers[0]["result"]["capabilities"]["tools"].is_object());
        let tools = answers[1]["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, OperationName::ALL.map(OperationName::as_str));
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
        let description = |name: &str| {
            tools.iter().find(|tool| tool["name"] == name).unwrap()["description"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert!(description("set_step_profile").contains("next attempt"));
        assert!(description("set_variables").contains("queued"));
        assert!(description("repo_push_branch").contains("NEW branch"));

        assert_eq!(answers[2]["result"]["isError"], false);
        assert!(answers[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("step 'build' is profiled"));
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].operation, "set_step_profile");
        assert_eq!(
            seen[0].arguments,
            json!({ "step_id": "build", "effort": "high" })
        );
    }

    #[tokio::test]
    async fn a_refusal_is_a_normal_result_and_a_broken_socket_is_a_tool_error() {
        let refused = Fake::new(Ok(OperationReply::refused("no such step")));
        let answers = talk(&refused, &[call(1, "task_status", json!({}))]).await;
        assert_eq!(answers[0]["result"]["isError"], false);
        assert!(answers[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("refused: no such step"));

        let broken = Fake::new(Err("the runner cannot be reached".to_string()));
        let answers = talk(
            &broken,
            &[
                call(1, "task_status", json!({})),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
            ],
        )
        .await;
        assert_eq!(answers[0]["result"]["isError"], true);
        assert!(answers[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cannot be reached"));
        // The helper still answers.
        assert!(answers[1]["result"].is_object());
    }

    #[tokio::test]
    async fn invalid_calls_are_refused_before_the_socket() {
        let fake = Fake::new(Ok(OperationReply::applied("done", None)));
        let answers = talk(
            &fake,
            &[
                call(1, "set_step_profile", json!({ "model": "fast" })),
                call(2, "set_step_profile", json!({ "step_id": "build" })),
                call(3, "set_variables", json!({ "values": {} })),
                call(4, "repo_push_branch", json!({ "repository": "app" })),
                call(5, "task_status", json!({ "extra": 1 })),
                call(6, "transition", json!({})),
                json!({ "jsonrpc": "2.0", "id": 7, "method": "resources/list" }),
            ],
        )
        .await;

        for answer in &answers[..5] {
            assert_eq!(answer["result"]["isError"], true, "{answer}");
        }
        assert_eq!(answers[5]["error"]["code"], INVALID_PARAMS);
        assert_eq!(answers[6]["error"]["code"], METHOD_NOT_FOUND);
        assert!(fake.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_missing_socket_gives_an_error_result() {
        let missing = SocketTransport::new("/nonexistent/narsor/operations.sock", "t");
        let answers = talk(&missing, &[call(1, "task_status", json!({}))]).await;
        assert_eq!(answers[0]["result"]["isError"], true);

        let unset = SocketTransport {
            socket: None,
            token: String::new(),
        };
        let answers = talk(&unset, &[call(1, "task_status", json!({}))]).await;
        assert!(answers[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(CONDUCTOR_SOCKET_ENV));
    }

    #[tokio::test]
    async fn the_socket_transport_sends_its_token_and_reads_the_reply() {
        let dir = std::env::temp_dir().join(format!("narsor-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("op.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let peer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            BufReader::new(read).read_line(&mut line).await.unwrap();
            let reply = OperationReply::applied("ok", Some(json!({ "step": "build" })));
            let mut bytes = serde_json::to_vec(&reply).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).await.unwrap();
            serde_json::from_str::<OperationRequest>(&line).unwrap()
        });

        let transport = SocketTransport::new(&path, "secret-token");
        let answers = talk(&transport, &[call(1, "task_status", json!({}))]).await;

        let request = peer.await.unwrap();
        assert_eq!(request.token, "secret-token");
        assert_eq!(request.operation, "task_status");
        let text = answers[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("applied: ok"));
        assert!(text.contains("\"step\": \"build\""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
