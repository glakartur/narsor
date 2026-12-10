//! The `kubectl` CLI with the user's own kubeconfig, context and
//! credentials. Objects go to it on stdin, never on the command line, so a
//! Secret's values appear in no process list. Every name it gets is checked
//! first and joined to its option (`--namespace=…`) or its kind
//! (`secret/…`), so no value can be read as an option.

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
        if !is_dns_subdomain(name) {
            return Err(CliError::usage(format!(
                "{kind} name {name:?} is not a Kubernetes object name"
            )));
        }
        let object = format!("{kind}/{name}");
        let output = self.run(&["get", &object, "-o", "json", "--ignore-not-found"], None)?;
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
            if context.is_empty() || context.chars().any(char::is_control) {
                return Err(CliError::usage(format!(
                    "context {context:?} is not usable"
                )));
            }
            command.arg(format!("--context={context}"));
        }
        if let Some(namespace) = &self.namespace {
            if !is_dns_label(namespace) {
                return Err(CliError::usage(format!(
                    "namespace {namespace:?} is not a Kubernetes namespace name"
                )));
            }
            command.arg(format!("--namespace={namespace}"));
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

/// Whether `name` is a DNS label (RFC 1123), as a namespace name is: at most
/// 63 lower-case letters, digits and `-`, starting and ending with a letter
/// or digit.
pub fn is_dns_label(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Whether `name` is a DNS subdomain (RFC 1123), as most object names are:
/// at most 253 characters, DNS labels joined by `.`.
pub fn is_dns_subdomain(name: &str) -> bool {
    name.len() <= 253 && name.split('.').all(is_dns_label)
}
