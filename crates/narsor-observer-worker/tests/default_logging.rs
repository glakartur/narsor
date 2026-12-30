//! The worker logs to stderr at `info` when nothing sets `RUST_LOG`: a
//! Kubernetes worker Pod gets no `RUST_LOG`, and its log must still show
//! what the worker does (issue #302).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// A control plane stub on a free port: one run (`exit 0`) for any claim,
/// "accepted" for its result, "not ended" for the rest. Returns its URL.
fn stub_control_plane() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read until the headers and the whole body arrived.
                loop {
                    let Ok(read) = stream.read(&mut chunk) else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    let Some(split) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text[..split]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if buffer.len() >= split + 4 + length {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buffer).to_string();
                let line = request.lines().next().unwrap_or_default();
                let body = if line.contains("/claim") {
                    serde_json::json!({"run": {
                        "run_id": "q~a~1", "phase": "in", "queue": "q",
                        "automation": "a", "token": "t", "script_digest": "sha256:x",
                        "script": "exit 0", "input": {}, "secrets": [],
                        "timeout_secs": 30, "deadline": "2099-01-01T00:00:00Z"
                    }})
                } else if line.contains("/result") {
                    serde_json::json!({"run_id": "q~a~1", "status": "succeeded"})
                } else {
                    serde_json::json!({"ended": false})
                }
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

/// The stderr of a `--once` worker against the stub, with `rust_log` set
/// or removed. The worker must handle the stub's run and exit 0, so a
/// missing line means it was not logged, not that the worker did not run.
fn worker_stderr(rust_log: Option<&str>) -> String {
    let binary = std::env::var("CARGO_BIN_EXE_narsor-observer-worker")
        .expect("cargo names the worker binary");
    let mut command = Command::new(binary);
    command
        .args([
            "--server",
            &stub_control_plane(),
            "--once",
            "--insecure-same-user",
        ])
        .env("NARSOR_OBSERVER_WORKER_KEY", "nsw.test-key");
    match rust_log {
        Some(value) => command.env("RUST_LOG", value),
        None => command.env_remove("RUST_LOG"),
    };
    let output = command.output().expect("the worker binary starts");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(output.status.success(), "stderr: {stderr}");
    stderr
}

#[test]
fn a_worker_without_rust_log_logs_its_start_and_its_run_at_info() {
    let stderr = worker_stderr(None);
    assert!(
        stderr.contains("observer worker: started"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("claimed a run"), "stderr: {stderr}");
}

#[test]
fn a_set_rust_log_wins_over_the_default() {
    let stderr = worker_stderr(Some("error"));
    assert!(
        !stderr.contains("observer worker: started"),
        "stderr: {stderr}"
    );
}
