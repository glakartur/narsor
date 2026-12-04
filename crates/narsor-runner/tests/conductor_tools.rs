//! The built `narsor-runner conductor-tools` helper over a real pipe and a
//! real Unix socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};

use narsor_protocol::conductor_ops::{
    OperationReply, OperationRequest, CONDUCTOR_SOCKET_ENV, CONDUCTOR_TOKEN_ENV,
};
use serde_json::{json, Value};

#[test]
fn helper_lists_tools_forwards_a_call_and_exits_when_stdin_ends() {
    let dir = std::env::temp_dir().join(format!("narsor-ct-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("op.sock");
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let reply = OperationReply::refused("not now");
        let mut stream = stream;
        writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
        serde_json::from_str::<OperationRequest>(&line).unwrap()
    });

    let mut child = Command::new(env!("CARGO_BIN_EXE_narsor-runner"))
        .arg("conductor-tools")
        .env(CONDUCTOR_SOCKET_ENV, &socket)
        .env(CONDUCTOR_TOKEN_ENV, "turn-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |message: Value| -> Value {
        writeln!(stdin, "{message}").unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let listed = ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 6);
    let called = ask(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "task_status", "arguments": {} } }));
    assert_eq!(called["result"]["isError"], false);
    assert!(called["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("not now"));

    drop(stdin);
    assert!(child.wait().unwrap().success());
    let request = peer.join().unwrap();
    assert_eq!(request.token, "turn-token");
    assert_eq!(request.operation, "task_status");
    let _ = std::fs::remove_dir_all(&dir);
}
