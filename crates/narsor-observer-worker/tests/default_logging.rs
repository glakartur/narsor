//! The worker logs to stderr at `info` when nothing sets `RUST_LOG`: a
//! Kubernetes worker Pod gets no `RUST_LOG`, and its log must still show
//! what the worker does (issue #302).

use std::process::Command;

#[test]
fn a_worker_without_rust_log_writes_its_start_to_stderr() {
    // Nothing listens on port 1: the one claim of `--once` fails at once.
    let binary = std::env::var("CARGO_BIN_EXE_narsor-observer-worker")
        .expect("cargo names the worker binary");
    let output = Command::new(binary)
        .args([
            "--server",
            "http://127.0.0.1:1",
            "--once",
            "--insecure-same-user",
        ])
        .env_remove("RUST_LOG")
        .env("NARSOR_OBSERVER_WORKER_KEY", "nsw.test-key")
        .output()
        .expect("the worker binary starts");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("observer worker: started"),
        "stderr: {stderr}"
    );
}
