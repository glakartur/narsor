//! The `kubectl` CLI with the user's own kubeconfig, context and
//! credentials. Objects go to it on stdin, never on the command line, so a
//! Secret's values appear in no process list.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::cli::commands::CliError;

/// The kubeconfig context and namespace every call runs in; `None` uses
/// kubectl's own default.
#[derive(Debug, Clone)]
pub struct Kubectl {
    /// The program, `kubectl` by default.
    pub program: PathBuf,
    /// `--context`.
    pub context: Option<String>,
    /// `--namespace`.
    pub namespace: Option<String>,
}

impl Kubectl {
    /// The object `kind`/`name`, `None` when it does not exist.
    pub fn get(&self, kind: &str, name: &str) -> Result<Option<Value>, CliError> {
        let output = self.run(
            &["get", kind, name, "-o", "json", "--ignore-not-found"],
            None,
        )?;
        if output.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&output).map(Some).map_err(|error| {
            CliError::failure(format!(
                "kubectl get {kind} {name} printed no JSON object: {error}"
            ))
        })
    }

    /// Creates `object`.
    pub fn create(&self, object: &Value) -> Result<(), CliError> {
        self.run(&["create", "-f", "-"], Some(object)).map(drop)
    }

    /// Replaces `object`.
    pub fn replace(&self, object: &Value) -> Result<(), CliError> {
        self.run(&["replace", "-f", "-"], Some(object)).map(drop)
    }

    fn run(&self, args: &[&str], stdin: Option<&Value>) -> Result<String, CliError> {
        let mut command = Command::new(&self.program);
        if let Some(context) = &self.context {
            command.args(["--context", context]);
        }
        if let Some(namespace) = &self.namespace {
            command.args(["--namespace", namespace]);
        }
        command
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let shown = format!("kubectl {}", args.join(" "));
        let mut child = command.spawn().map_err(|error| {
            CliError::failure(format!("cannot run {}: {error}", self.program.display()))
        })?;
        if let Some(object) = stdin {
            let mut pipe = child.stdin.take().expect("stdin is piped");
            let bytes = serde_json::to_vec(object).expect("a JSON value serializes");
            // A kubectl that ends early reports why on stderr, read below.
            let _ = pipe.write_all(&bytes);
        }
        let output = child
            .wait_with_output()
            .map_err(|error| CliError::failure(format!("cannot run {shown}: {error}")))?;
        if !output.status.success() {
            return Err(CliError::failure(format!(
                "{shown} failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}
