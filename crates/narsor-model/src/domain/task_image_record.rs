//! The validation of a published task image record
//! ([`narsor_protocol::controller::TaskImageRecord`]).
//!
//! A record comes from a remote party for everyone who reads it: the server
//! checks it on `PUT`, and a controller checks it again before it runs the
//! image. Both call [`record_problems`], which applies the image, secret and
//! `home` rules of the runtime files ([`crate::domain::runtime_catalog`]).
//! The server adds [`publication_problems`]: what only a new record may not
//! have.

use std::collections::{BTreeMap, BTreeSet};

use narsor_protocol::controller::{
    is_automation_secret_env, reference_credentials_problem, RuntimeKind, TaskImageRecord,
    TaskImageReference, TaskImageSecret, TASK_IMAGE_RECORD_VERSION,
};

use crate::domain::catalog_set::split_qualified;
use crate::domain::runtime_catalog::{
    component_name_problem, home_from_problem, is_fingerprint, is_relative_inside,
    ComponentSecretConfig,
};
use crate::domain::{is_reference_name, ImageDigest, ImageReference, ImageSpec};

/// The longest Docker daemon id or component version a record may carry.
const MAX_TEXT_LEN: usize = 256;

/// Every problem with `record`, empty when it is usable. Each one names its
/// field.
pub fn record_problems(record: &TaskImageRecord) -> Vec<String> {
    let mut problems = Vec::new();
    if record.version != TASK_IMAGE_RECORD_VERSION {
        // The other fields may mean something else in another format.
        problems.push(format!(
            "version: {} is not supported; this Narsor reads version {TASK_IMAGE_RECORD_VERSION}",
            record.version
        ));
        return problems;
    }

    let local = match &record.image {
        TaskImageReference::Registry { reference } => {
            if let Some(problem) = pinned_reference_problem(reference) {
                problems.push(format!("image.reference: {problem}"));
            }
            false
        }
        TaskImageReference::Local { id, daemon_id } => {
            if ImageDigest::parse(id.as_str()).is_err() {
                problems.push(format!(
                    "image.id: '{id}' must be 'sha256:' followed by 64 lowercase hex characters"
                ));
            }
            if let Some(problem) = narsor_protocol::controller::daemon_id_problem(daemon_id) {
                problems.push(format!("image.daemon_id: {problem}"));
            }
            true
        }
        TaskImageReference::Unrecognized => {
            problems.push("image.kind: unknown kind; use 'registry' or 'local'".to_string());
            false
        }
    };

    if let Some(problem) = reference_credentials_problem(&record.base.reference) {
        problems.push(format!("base.reference: {problem}"));
    } else if let Err(error) = ImageReference::parse(&record.base.reference) {
        problems.push(format!("base.reference: {error}"));
    }
    if let Some(digest) = &record.base.digest {
        if let Err(error) = ImageDigest::parse(digest.as_str()) {
            problems.push(format!("base.digest: {error}"));
        }
    }

    for (name, reference) in &record.tools {
        if !is_reference_name(name) {
            problems.push(format!("tools: '{name}' is not a usable name"));
        }
        if let Some(problem) = pinned_reference_problem(reference) {
            problems.push(format!("tools.{name}: {problem}"));
        }
    }

    let mut targets = BTreeMap::new();
    for (index, secret) in record.secrets.iter().enumerate() {
        check_secret(
            secret,
            &format!("secrets[{index}]"),
            &mut targets,
            &mut problems,
        );
    }

    let mut names = BTreeSet::new();
    for (index, component) in record.components.iter().enumerate() {
        let field = format!("components[{index}]");
        if let Some(problem) = component_name_problem(&component.name) {
            problems.push(format!("{field}.name: {problem}"));
        } else if !names.insert(component.name.as_str()) {
            problems.push(format!(
                "{field}.name: '{}' is listed twice",
                component.name
            ));
        }
        if let Some(problem) = component
            .version
            .as_deref()
            .and_then(|version| text_problem(version, true))
        {
            problems.push(format!("{field}.version: {problem}"));
        }
        if ImageDigest::parse(component.script_hash.as_str()).is_err() {
            problems.push(format!(
                "{field}.script_hash: '{}' must be 'sha256:' followed by 64 lowercase hex \
                 characters",
                component.script_hash
            ));
        }
        for (secret_index, secret) in component.secrets.iter().enumerate() {
            check_secret(
                secret,
                &format!("{field}.secrets[{secret_index}]"),
                &mut targets,
                &mut problems,
            );
        }
        if !component.home.is_empty() && !local {
            problems.push(format!(
                "{field}.home: only an image published as a local image id may copy host \
                 configuration; a registry image runs on another computer"
            ));
        }
        for (home_index, home) in component.home.iter().enumerate() {
            let field = format!("{field}.home[{home_index}]");
            if let Some(problem) = home_from_problem(&home.from) {
                problems.push(format!("{field}.from: {problem}"));
            }
            if !is_relative_inside(&home.to) {
                problems.push(format!(
                    "{field}.to: '{}' must be a relative path inside the private HOME, \
                     without '.' or '..' components",
                    home.to
                ));
            }
        }
    }

    if !is_fingerprint(&record.definition_hash) {
        problems.push(format!(
            "definition_hash: '{}' is not 64 lower-case hex digits",
            record.definition_hash
        ));
    }
    problems
}

/// Why `record` may not be published for the runtime `kind`, on top of
/// [`record_problems`]: what a definition file cannot say any more, or never
/// could. A record stored by an older version may still have the first.
pub fn publication_problems(kind: RuntimeKind, record: &TaskImageRecord) -> Vec<String> {
    let mut problems = Vec::new();
    if !record.tools.is_empty() {
        problems.push(
            "tools: tool images are not supported any more; make each tool a component, or use a \
             base image that has it"
                .to_string(),
        );
    }
    if !record.secrets.is_empty() {
        problems.push(
            "secrets: an image has no secrets of its own any more; make each one a component \
             that has only this secret"
                .to_string(),
        );
    }
    for (index, component) in record.components.iter().enumerate() {
        let field = format!("components[{index}]");
        if split_qualified(&component.name).is_some() && !component.home.is_empty() {
            problems.push(format!(
                "{field}.home: '{}' is a component of a catalog set, which may not copy files of \
                 this computer",
                component.name
            ));
        }
        if kind != RuntimeKind::Automation {
            continue;
        }
        for (secret_index, secret) in component.secrets.iter().enumerate() {
            if let Some(env) = secret
                .env
                .as_deref()
                .filter(|env| !is_automation_secret_env(env))
            {
                problems.push(format!(
                    "{field}.secrets[{secret_index}]: environment variable '{env}' must be \
                     [A-Z_][A-Z0-9_]* for automation scripts, and not one that the worker sets"
                ));
            }
        }
    }
    problems
}

/// Why `reference` is not a `repository@sha256:…` reference without
/// credentials, if it is not.
fn pinned_reference_problem(reference: &str) -> Option<String> {
    reference_credentials_problem(reference).or_else(|| {
        ImageSpec::pinned(reference)
            .check()
            .err()
            .map(|error| error.to_string())
    })
}

/// Why `text` cannot be stored and shown as one value, if it cannot.
fn text_problem(text: &str, spaces_allowed: bool) -> Option<String> {
    if text.is_empty() {
        Some("it is empty".to_string())
    } else if text.len() > MAX_TEXT_LEN {
        Some(format!("it is longer than {MAX_TEXT_LEN} bytes"))
    } else if text.chars().any(char::is_control)
        || (!spaces_allowed && text.chars().any(char::is_whitespace))
    {
        Some(format!(
            "'{}' contains control characters or spaces",
            text.escape_debug()
        ))
    } else {
        None
    }
}

/// The secret rules of `component.yaml`: a usable name, exactly one delivery,
/// no reserved target, and no target delivered twice in the record.
fn check_secret(
    secret: &TaskImageSecret,
    field: &str,
    targets: &mut BTreeMap<String, String>,
    problems: &mut Vec<String>,
) {
    ComponentSecretConfig {
        name: secret.name.clone(),
        env: secret.env.clone(),
        file: secret.file.clone(),
    }
    .check(field, targets, problems);
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn record(changes: serde_json::Value) -> TaskImageRecord {
        let mut json = serde_json::json!({
            "version": 1,
            "image": { "kind": "local", "id": DIGEST, "daemon_id": "ABCD:EFGH" },
            "user": "1000:1000",
            "base": { "reference": "debian:trixie-slim", "digest": DIGEST },
            "tools": { "gh": format!("ghcr.io/narsor/tools/gh@{DIGEST}") },
            "secrets": [{ "name": "db", "env": "DB_PASSWORD" }],
            "components": [{
                "name": "team/glab",
                "version": "glab 1.52.0 (2026-11-01)",
                "script_hash": DIGEST,
                "secrets": [{ "name": "netrc", "file": ".netrc" }],
                "home": [{ "from": "~/.config/glab-cli", "to": ".config/glab-cli" }],
            }],
            "definition_hash": "ab".repeat(32),
        });
        for (key, value) in changes.as_object().expect("an object of changes") {
            match key.split_once('.') {
                Some((outer, inner)) => json[outer][inner] = value.clone(),
                None => json[key] = value.clone(),
            }
        }
        serde_json::from_value(json).expect("the record parses")
    }

    #[test]
    fn a_complete_local_record_is_valid() {
        assert_eq!(
            record_problems(&record(serde_json::json!({}))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_unusable_record_is_refused_with_the_field_it_names() {
        let registry_with_home = serde_json::json!({
            "image": { "kind": "registry", "reference": format!("ghcr.io/acme/task@{DIGEST}") },
        });
        let cases = [
            (
                serde_json::json!({ "version": 2 }),
                "version: 2 is not supported",
            ),
            (
                serde_json::json!({ "image": { "kind": "registry", "reference": "ghcr.io/acme/task:1" } }),
                "image.reference",
            ),
            (
                serde_json::json!({ "image": {
                    "kind": "registry",
                    "reference": format!("user:pass@ghcr.io/acme/task@{DIGEST}"),
                } }),
                "image.reference: the image reference must not carry credentials",
            ),
            (
                serde_json::json!({ "image": { "kind": "local", "id": "sha256:abc", "daemon_id": "x" } }),
                "image.id",
            ),
            (
                serde_json::json!({ "image": { "kind": "oci_layout" } }),
                "image.kind",
            ),
            (
                serde_json::json!({ "base.digest": "latest" }),
                "base.digest",
            ),
            (
                serde_json::json!({ "secrets": [{ "name": "t", "env": "NARSOR_TOKEN" }] }),
                "secrets[0]: environment variable 'NARSOR_TOKEN' is reserved",
            ),
            (
                serde_json::json!({ "secrets": [{ "name": "t", "env": "ANTHROPIC_API_KEY" }] }),
                "secrets[0]: environment variable 'ANTHROPIC_API_KEY' is reserved",
            ),
            (
                serde_json::json!({ "secrets": [{ "name": "t", "file": ".netrc" }] }),
                "components[0].secrets[0]: file ~/.netrc is already delivered by secrets[0]",
            ),
            (
                registry_with_home,
                "components[0].home: only an image published as a local",
            ),
            (
                serde_json::json!({ "components": [{ "name": "a/b/c", "script_hash": DIGEST }] }),
                "components[0].name: 'a/b/c' must match",
            ),
            (
                serde_json::json!({ "definition_hash": "x" }),
                "definition_hash",
            ),
        ];
        for (changes, expected) in cases {
            let problems = record_problems(&record(changes.clone()));
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "{changes}: {problems:?}"
            );
        }
    }
}
