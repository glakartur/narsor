//! User profiles (R16).
//!
//! A profile is what one user adds to a task's environment: allowed
//! settings, skills and credentials. It is stored as `{catalog}/profiles/{id}.yaml`:
//!
//! ```yaml
//! version: 3
//! harness: claude-code          # optional preferred harness
//! settings: { editor: vim }
//! skills: [code-review]
//! secrets:
//!   - { name: github-token, env: GH_TOKEN }
//!   - { name: npm-token, file: .npmrc }
//! ```
//!
//! A secret is declared with its name and how the runner receives it
//! (`env` or `file`, exactly one); the optional `tool` is only a label. The
//! controller locates the value by name in its own secret store.
//!
//! A profile adds no programs: a tool is a component of `runtime-runner`. A
//! profile of an older version that names `tools` is refused.
//!
//! The `version` is the owner's own counter (R18); the resolved environment
//! additionally records a digest of the whole profile, so an edit that forgot
//! to bump it still yields a different environment identity.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};

use narsor_model::domain::{canonical_sha256, is_reference_name, ResolvedProfile, SecretDelivery};

pub use narsor_model::domain::DEFAULT_PROFILE;

/// One user profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRecord {
    /// Identifier, carried by the file name.
    #[serde(skip)]
    pub id: String,
    /// The owner's version counter.
    pub version: u32,
    /// Free-form note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Preferred harness for agent steps that name none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Allowed settings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    /// Skills, materialized from the runtime bundle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Read only to refuse a profile of an older version that names any
    /// ([`Self::problems`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The credentials the profile adds, each with its delivery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<ProfileSecret>,
}

/// One credential a profile declares:
/// `{ name, env: VARIABLE }` or `{ name, file: path/under/home }`, with an
/// optional `tool`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProfileSecret {
    /// The name the controller finds the value by.
    pub name: String,
    /// Deliver as this environment variable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Deliver as this file, relative to the private HOME.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The tool the credential is for; the secret's name when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

impl ProfileSecret {
    /// A secret delivered as environment variable `variable`.
    pub fn env(name: impl Into<String>, variable: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            env: Some(variable.into()),
            ..Self::default()
        }
    }

    /// How the runner receives it; `None` unless exactly one of `env` and
    /// `file` is set.
    pub fn delivery(&self) -> Option<SecretDelivery> {
        match (&self.env, &self.file) {
            (Some(env), None) => Some(SecretDelivery::Env(env.clone())),
            (None, Some(file)) => Some(SecretDelivery::File(file.clone())),
            _ => None,
        }
    }

    /// The tool the reference names.
    pub fn tool(&self) -> &str {
        self.tool.as_deref().unwrap_or(&self.name)
    }
}

/// The shape a profile secret is written in, named when an entry has
/// another one.
const PROFILE_SECRET_SHAPE: &str =
    "{ name: <secret>, env: <VARIABLE> } or { name: <secret>, file: <path under HOME> }, \
     with an optional 'tool'";

impl<'de> Deserialize<'de> for ProfileSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Declared {
            name: String,
            #[serde(default)]
            env: Option<String>,
            #[serde(default)]
            file: Option<String>,
            #[serde(default)]
            tool: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Plain(String),
            Declared(Declared),
        }
        match Either::deserialize(deserializer).map_err(|_| {
            serde::de::Error::custom(format!(
                "a profile secret is written as {PROFILE_SECRET_SHAPE}"
            ))
        })? {
            Either::Plain(name) => Err(serde::de::Error::custom(format!(
                "profile secret '{name}' is a plain name; write it as {PROFILE_SECRET_SHAPE}"
            ))),
            Either::Declared(Declared {
                name,
                env,
                file,
                tool,
            }) => Ok(Self {
                name,
                env,
                file,
                tool,
            }),
        }
    }
}

impl ProfileRecord {
    /// An empty profile at version 0 — what [`DEFAULT_PROFILE`] means when no
    /// file defines it, so a fresh installation needs no profile file.
    pub fn empty(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    /// The profile `id` from the `text` of its file, not checked yet
    /// ([`Self::problems`]). The error says what cannot be read.
    pub fn parse(id: &str, text: &str) -> Result<Self, String> {
        let record: Self = serde_yaml::from_str(text).map_err(|error| error.to_string())?;
        Ok(Self {
            id: id.to_string(),
            ..record
        })
    }

    /// Every problem with the profile, empty when it is usable.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !is_reference_name(&self.id) {
            problems.push(format!("profile id '{}' is not a usable name", self.id));
        }
        if let Some(harness) = &self.harness {
            if harness.trim().is_empty() {
                problems.push("harness is blank".to_string());
            }
        }
        for key in self.settings.keys() {
            if !is_reference_name(key) {
                problems.push(format!("settings: key '{key}' is not a usable name"));
            }
        }
        if !self.tools.is_empty() {
            let components: Vec<String> = self
                .tools
                .iter()
                .map(|tool| format!("add '{tool}' as a component of runtime-runner"))
                .collect();
            problems.push(format!(
                "tools: a profile cannot add tools any more; {}, then delete 'tools' from the \
                 profile",
                components.join(", ")
            ));
        }
        let secret_names: Vec<String> = self.secrets.iter().map(|s| s.name.clone()).collect();
        for (field, names) in [("skills", &self.skills), ("secrets", &secret_names)] {
            let mut seen = BTreeSet::new();
            for name in names {
                if !is_reference_name(name) {
                    problems.push(format!("{field}: '{name}' is not a usable name"));
                } else if !seen.insert(name) {
                    problems.push(format!("{field}: '{name}' is listed twice"));
                }
            }
        }
        let mut targets = BTreeMap::new();
        for secret in &self.secrets {
            let Some(delivery) = secret.delivery() else {
                problems.push(format!(
                    "secrets: '{}' must set exactly one of 'env' and 'file'",
                    secret.name
                ));
                continue;
            };
            if let Some(problem) = delivery.problem() {
                problems.push(format!("secrets: '{}': {problem}", secret.name));
            } else if let Some(first) = targets.insert(delivery.to_string(), &secret.name) {
                problems.push(format!(
                    "secrets: '{}' and '{first}' are both delivered as {delivery}",
                    secret.name
                ));
            }
            if secret
                .tool
                .as_deref()
                .is_some_and(|tool| !is_reference_name(tool))
            {
                problems.push(format!(
                    "secrets: the tool of '{}' is not a usable name",
                    secret.name
                ));
            }
        }
        problems
    }

    /// The profile as a task records it.
    pub fn resolve(&self) -> ResolvedProfile {
        let mut skills = self.skills.clone();
        skills.sort();
        let content = serde_json::to_value(self).expect("a profile always serializes");
        ResolvedProfile {
            id: self.id.clone(),
            version: self.version,
            digest: canonical_sha256(&content),
            settings: self.settings.clone(),
            skills,
            // Only an environment of an older version has any.
            tools: Vec::new(),
        }
    }
}
