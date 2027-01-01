//! Shared catalog sets: the set file a git repository publishes, the
//! registration file `{catalog}/catalog-sets.yaml` that names the sets of an
//! instance, and the qualified names `<prefix>/<name>` of set items.
//!
//! A set file lists the items of a set by their path in the repository:
//!
//! ```yaml
//! version: 1                       # optional, the only version
//! name: Team tools
//! description: Shared review flow
//! workflows: [workflows/review.yaml]       # item name: the file stem
//! automations: [automations/ci-green]      # item name: the folder name
//! queues: [queues/merge-requests.yaml]
//! repositories: [repositories/app.yml]
//! components: [components/glab]
//! egress:                          # optional: task egress allowlist entries
//!   - host: pypi.org
//!   - cidr: 10.2.0.0/16
//!     ports: [5432]
//! ```
//!
//! The registration file names the sets of the instance:
//!
//! ```yaml
//! sets:
//!   team:                          # the prefix, once per file
//!     url: https://git.example.com/team/catalog.git
//!     ref: v1.2.0                  # optional: the default branch when unset
//!     file: narsor-set.yaml
//!     secret: team-catalog-token   # optional: a file of the secrets directory
//!     local_files:                 # optional: the owner's files for the slots
//!       claude-home:               # of the set's component claude-home
//!         agents: ~/.claude/AGENTS.md
//! ```
//!
//! `sets` is a map from the prefix to the entry. An entry has no `prefix`
//! field, a prefix that occurs twice makes the file unusable, and the old
//! list form does not parse.
//!
//! The checks here return every problem, not only the first, so the set
//! status can name all of them.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};

use narsor_shared::catalog_paths::{
    AUTOMATIONS_DIR, CATALOG_SETS_FILE, COMPONENTS_DIR, QUEUES_DIR, REPOSITORIES_DIR, WORKFLOWS_DIR,
};

pub use narsor_shared::qualified_name::{
    plain_part, qualify, resolve_reference, set_prefix_problem, split_qualified, Lookup,
    MAX_SET_PREFIX_LEN, QUALIFIED_SEPARATOR,
};

use crate::domain::observer_name::name_like_problem;
use crate::domain::runtime_catalog::is_relative_inside;
use crate::domain::task_egress::EgressEntry;

/// The only set file version this server reads.
pub const SET_FILE_VERSION: u32 = 1;

/// The kinds of items a set can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SetItemKind {
    Workflow,
    Automation,
    Queue,
    Repository,
    Component,
}

impl SetItemKind {
    /// Every kind, in the order of the set file.
    pub const ALL: [SetItemKind; 5] = [
        SetItemKind::Workflow,
        SetItemKind::Automation,
        SetItemKind::Queue,
        SetItemKind::Repository,
        SetItemKind::Component,
    ];

    /// The key of the kind in the set file, which is also its directory in
    /// a local copy of the set.
    pub fn key(self) -> &'static str {
        match self {
            SetItemKind::Workflow => WORKFLOWS_DIR,
            SetItemKind::Automation => AUTOMATIONS_DIR,
            SetItemKind::Queue => QUEUES_DIR,
            SetItemKind::Repository => REPOSITORIES_DIR,
            SetItemKind::Component => COMPONENTS_DIR,
        }
    }

    /// The kind as a message names one item of it: `workflow`, `queue`, …
    pub fn noun(self) -> &'static str {
        match self {
            SetItemKind::Workflow => "workflow",
            SetItemKind::Automation => "automation",
            SetItemKind::Queue => "queue",
            SetItemKind::Repository => "repository",
            SetItemKind::Component => "component",
        }
    }

    /// Whether an item of this kind is a folder (automations, components)
    /// and not one YAML file.
    pub fn is_folder(self) -> bool {
        matches!(self, SetItemKind::Automation | SetItemKind::Component)
    }

    /// The item name that `path` gives: the file stem of a `.yaml` or
    /// `.yml` file, or the name of a folder. `None` when `path` is not a
    /// relative path inside the set, or a file item does not end in
    /// `.yaml` or `.yml`.
    pub fn item_name(self, path: &str) -> Option<&str> {
        if !is_relative_inside(path) {
            return None;
        }
        let last = path.rsplit('/').next()?;
        if self.is_folder() {
            return Some(last);
        }
        last.strip_suffix(".yaml")
            .or_else(|| last.strip_suffix(".yml"))
            .filter(|stem| !stem.is_empty())
    }
}

/// One item of a set file: its name and its path in the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetItem<'a> {
    pub name: &'a str,
    pub path: &'a str,
}

/// The set file of a shared catalog set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetFile {
    /// The format version. Only [`SET_FILE_VERSION`] is read.
    #[serde(default = "default_version")]
    pub version: u32,
    /// The display name of the set.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    /// The runtime files of the set, named by path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtimes: Option<SetRuntimes>,
    /// The task egress allowlist entries that the set adds to the instance.
    /// They reach the instance only with a catalogue approval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<EgressEntry>,
}

/// The `runtimes` map of the set file: the path of each runtime file of the
/// set, from the repository root like the listed items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRuntimes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<String>,
}

fn default_version() -> u32 {
    SET_FILE_VERSION
}

impl SetFile {
    /// Parses the set file text and checks it: the file, or every problem
    /// (a parse error names an unknown key).
    pub fn read(text: &str) -> Result<SetFile, Vec<String>> {
        let file: SetFile =
            serde_yaml::from_str(text).map_err(|error| vec![format!("set file: {error}")])?;
        let problems = file.problems();
        if problems.is_empty() {
            Ok(file)
        } else {
            Err(problems)
        }
    }

    /// The paths listed for `kind`.
    pub fn paths(&self, kind: SetItemKind) -> &[String] {
        match kind {
            SetItemKind::Workflow => &self.workflows,
            SetItemKind::Automation => &self.automations,
            SetItemKind::Queue => &self.queues,
            SetItemKind::Repository => &self.repositories,
            SetItemKind::Component => &self.components,
        }
    }

    /// The items of `kind` whose path gives an item name, in file order.
    pub fn items(&self, kind: SetItemKind) -> Vec<SetItem<'_>> {
        self.paths(kind)
            .iter()
            .filter_map(|path| {
                kind.item_name(path).map(|name| SetItem {
                    name,
                    path: path.as_str(),
                })
            })
            .collect()
    }

    /// Every problem with the set file, empty when it is usable.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.version != SET_FILE_VERSION {
            problems.push(format!(
                "version: {} is not supported: this server reads version {SET_FILE_VERSION}",
                self.version
            ));
        }
        if self.name.trim().is_empty() {
            problems.push("name: blank".to_string());
        }
        for kind in SetItemKind::ALL {
            let key = kind.key();
            let mut names = BTreeSet::new();
            for path in self.paths(kind) {
                if !is_relative_inside(path) {
                    problems.push(format!(
                        "{key}: '{path}' is not a relative path inside the set"
                    ));
                    continue;
                }
                let Some(name) = kind.item_name(path) else {
                    problems.push(format!("{key}: '{path}' is not a '.yaml' or '.yml' file"));
                    continue;
                };
                if !names.insert(name) {
                    problems.push(format!(
                        "{key}: '{path}' gives the item name '{name}', which is listed twice"
                    ));
                }
            }
        }
        if let Some(runtimes) = &self.runtimes {
            for (key, path) in [
                ("runtimes.runner", &runtimes.runner),
                ("runtimes.automation", &runtimes.automation),
            ] {
                if let Some(path) = path {
                    if !is_relative_inside(path) {
                        problems.push(format!(
                            "{key}: '{path}' is not a relative path inside the set"
                        ));
                    }
                }
            }
        }
        for entry in &self.egress {
            problems.extend(
                entry
                    .problems()
                    .into_iter()
                    .map(|problem| format!("egress: {problem}")),
            );
        }
        problems
    }
}

/// The registration file `{catalog}/catalog-sets.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registrations {
    /// The registered sets in file order. The file is a map keyed by the
    /// prefix; `with` converts between it and this list.
    #[serde(default, with = "sets_by_prefix")]
    pub sets: Vec<RegisteredSet>,
}

/// The entry of `sets` in the registration file: a [`RegisteredSet`]
/// without its prefix, which is the key.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationEntry {
    url: String,
    #[serde(
        rename = "ref",
        default,
        deserialize_with = "blank_as_none",
        skip_serializing_if = "Option::is_none"
    )]
    git_ref: Option<String>,
    file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    credentials: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    local_files: LocalFileMappings,
}

/// Reads and writes `sets` as a map keyed by the prefix, in file order.
mod sets_by_prefix {
    use std::collections::BTreeSet;
    use std::fmt;

    use serde::de::{Error, MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserializer, Serializer};

    use super::{RegisteredSet, RegistrationEntry};

    pub fn serialize<S: Serializer>(sets: &[RegisteredSet], out: S) -> Result<S::Ok, S::Error> {
        let mut map = out.serialize_map(Some(sets.len()))?;
        for set in sets {
            let entry = RegistrationEntry {
                url: set.url.clone(),
                git_ref: set.git_ref.clone(),
                file: set.file.clone(),
                secret: set.secret.clone(),
                credentials: set.credentials.clone(),
                local_files: set.local_files.clone(),
            };
            map.serialize_entry(&set.prefix, &entry)?;
        }
        map.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<RegisteredSet>, D::Error> {
        struct SetsVisitor;

        impl<'de> Visitor<'de> for SetsVisitor {
            type Value = Vec<RegisteredSet>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map from the set prefix to its registration")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                let mut sets = Vec::new();
                while let Some(prefix) = map.next_key::<String>()? {
                    if !seen.insert(prefix.clone()) {
                        return Err(A::Error::custom(format!(
                            "the prefix '{prefix}' occurs twice"
                        )));
                    }
                    let entry: RegistrationEntry = map.next_value()?;
                    sets.push(RegisteredSet {
                        prefix,
                        url: entry.url,
                        git_ref: entry.git_ref,
                        file: entry.file,
                        secret: entry.secret,
                        credentials: entry.credentials,
                        local_files: entry.local_files,
                    });
                }
                Ok(sets)
            }
        }

        deserializer.deserialize_map(SetsVisitor)
    }
}

/// One registered set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredSet {
    /// The prefix of the qualified names of the set's items.
    pub prefix: String,
    /// The git URL. Its policy is checked when the set is fetched.
    pub url: String,
    /// The branch, tag or commit to track. `None` (or blank) is the default
    /// branch.
    #[serde(
        rename = "ref",
        default,
        deserialize_with = "blank_as_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub git_ref: Option<String>,
    /// The path of the set file in the repository.
    pub file: String,
    /// The name of a fetch secret. No fetch uses it: the owner's computer
    /// fetches with the owner's own git access. An automation or a component
    /// of a set that names it is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// The task secrets (`git_credential`) the set's repository entries may
    /// name. A set entry that names any other one is not usable: a set
    /// never reaches an instance credential the owner did not give it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
    /// The owner's local file or directory for each slot of a component of
    /// the set: component name, then slot name, then the path, absolute or
    /// starting with `~/`. Only the owner names local paths; the client reads
    /// them at a check and an approval. It plays no part in where the set is
    /// fetched from.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub local_files: LocalFileMappings,
}

/// The `local_files` of a registration: component, then slot, then the local
/// path.
pub type LocalFileMappings = BTreeMap<String, BTreeMap<String, String>>;

/// Whether `path` can name a local file of the owner: absolute, or starting
/// with `~/` for the home directory.
pub fn is_usable_local_path(path: &str) -> bool {
    path.starts_with('/') || path.strip_prefix("~/").is_some_and(|rest| !rest.is_empty())
}

fn blank_as_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.filter(|value| !value.trim().is_empty()))
}

impl Registrations {
    /// Parses the registration file text: the registrations, or the parse
    /// error. The entries are checked by [`Registrations::problems`].
    pub fn parse(text: &str) -> Result<Registrations, String> {
        serde_yaml::from_str(text).map_err(|error| format!("{CATALOG_SETS_FILE}: {error}"))
    }

    /// Every problem with the registrations, empty when all are usable.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for set in &self.sets {
            let at = format!("sets.{}", set.prefix);
            let entry = set.problems();
            problems.extend(entry.into_iter().map(|problem| format!("{at}: {problem}")));
        }
        problems
    }
}

/// The origin of the owner's own runtimes in an image tag. No set can have it
/// as its prefix.
pub const OWNER_ORIGIN: &str = "local";

impl RegisteredSet {
    /// Every problem with this entry alone, empty when it is usable.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(problem) = set_prefix_problem(&self.prefix) {
            problems.push(format!("prefix: {problem}"));
        } else if self.prefix == OWNER_ORIGIN {
            problems.push(format!(
                "prefix: '{OWNER_ORIGIN}' is reserved for the owner's catalog"
            ));
        }
        if self.url.trim().is_empty() {
            problems.push("url: blank".to_string());
        }
        if self.file.trim().is_empty() {
            problems.push("file: blank".to_string());
        } else if !is_relative_inside(&self.file) {
            problems.push(format!(
                "file: '{}' is not a relative path inside the repository",
                self.file
            ));
        }
        if let Some(secret) = &self.secret {
            if let Some(problem) = name_like_problem(secret, true) {
                problems.push(format!("secret: {problem}"));
            }
        }
        for credential in &self.credentials {
            if let Some(problem) = name_like_problem(credential, true) {
                problems.push(format!("credentials: {problem}"));
            }
        }
        for (component, slots) in &self.local_files {
            for (slot, path) in slots {
                if !is_usable_local_path(path) {
                    problems.push(format!(
                        "local_files.{component}.{slot}: '{path}' must be an absolute path or \
                         start with '~/'"
                    ));
                }
            }
        }
        problems
    }
}

/// Why `value` is not a valid name of an item type, if it is not. A value
/// without `/` must pass `plain_rule`. A value with `/` must be a qualified
/// name whose prefix passes [`set_prefix_problem`] and whose plain name
/// passes `plain_rule`.
pub fn qualified_name_problem(
    value: &str,
    plain_rule: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if !value.contains(QUALIFIED_SEPARATOR) {
        return plain_rule(value);
    }
    let Some((prefix, plain)) = split_qualified(value) else {
        return Some(format!(
            "'{value}' is not valid: a qualified name is '<prefix>/<name>', with one '/'"
        ));
    };
    set_prefix_problem(prefix).or_else(|| plain_rule(plain))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_file(yaml: &str) -> SetFile {
        serde_yaml::from_str(yaml).expect("set file parses")
    }

    fn registrations(yaml: &str) -> Registrations {
        Registrations::parse(yaml).expect("registrations parse")
    }

    #[test]
    fn a_full_set_file_reads_and_names_its_items() {
        let file = SetFile::read(concat!(
            "name: Team tools\n",
            "description: Shared review flow\n",
            "workflows: [workflows/review.yaml]\n",
            "automations: [automations/ci-green]\n",
            "queues: [queues/merge-requests.yml]\n",
            "repositories: [repositories/app.yaml]\n",
            "components: [components/glab]\n",
        ))
        .expect("the set file is usable");

        assert_eq!(file.version, SET_FILE_VERSION);
        let names = |kind| -> Vec<&str> { file.items(kind).iter().map(|item| item.name).collect() };
        assert_eq!(names(SetItemKind::Workflow), ["review"]);
        assert_eq!(names(SetItemKind::Automation), ["ci-green"]);
        assert_eq!(names(SetItemKind::Queue), ["merge-requests"]);
        assert_eq!(names(SetItemKind::Repository), ["app"]);
        assert_eq!(names(SetItemKind::Component), ["glab"]);
    }

    #[test]
    fn an_unknown_key_or_another_version_is_refused() {
        let unknown = SetFile::read("name: x\nprofiles: [a.yaml]\n").unwrap_err();
        assert!(unknown[0].contains("profiles"), "{unknown:?}");

        let version = SetFile::read("version: 2\nname: x\n").unwrap_err();
        assert!(version[0].contains("version: 2"), "{version:?}");
    }

    #[test]
    fn the_runtimes_map_reads_and_refuses_unknown_keys_and_empty_paths() {
        let file = SetFile::read("name: x\nruntimes: {runner: a/r.yaml}\n").unwrap();
        let runtimes = file.runtimes.unwrap();
        assert_eq!(runtimes.runner.as_deref(), Some("a/r.yaml"));
        assert_eq!(runtimes.automation, None);

        let unknown = SetFile::read("name: x\nruntimes: {foo: x.yaml}\n").unwrap_err();
        assert!(unknown[0].contains("foo"), "{unknown:?}");

        let empty = SetFile::read("name: x\nruntimes: {automation: ''}\n").unwrap_err();
        assert!(empty[0].contains("runtimes.automation"), "{empty:?}");
    }

    #[test]
    fn a_path_outside_the_set_or_a_repeated_item_name_is_a_problem() {
        let file = set_file(concat!(
            "name: x\n",
            "workflows: ['../x.yaml', /abs, 'a//b', 'a\\b', '', notes.txt]\n",
            "automations: [one/ci-green, two/ci-green]\n",
        ));

        let problems = file.problems();

        for path in ["'../x.yaml'", "'/abs'", "'a//b'", "'a\\b'", "''"] {
            assert!(
                problems
                    .iter()
                    .any(|problem| problem.contains(path) && problem.contains("relative path")),
                "{path} in {problems:?}"
            );
        }
        assert!(problems
            .iter()
            .any(|problem| problem.contains("'notes.txt'")));
        assert!(problems
            .iter()
            .any(|problem| problem.contains("'ci-green', which is listed twice")));
        assert_eq!(problems.len(), 7, "{problems:?}");
    }

    #[test]
    fn a_set_file_with_an_invalid_egress_entry_has_a_problem() {
        let file = set_file("name: x\negress: [{host: pypi.org}, {cidr: 10.0.0.0/8}]\n");

        let problems = file.problems();

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("egress: ") && problems[0].contains("'10.0.0.0/8'"),
            "{problems:?}"
        );
    }

    #[test]
    fn a_valid_registration_without_ref_or_secret_reads() {
        let parsed = registrations(concat!(
            "sets:\n",
            "  zeta:\n",
            "    url: https://git.example.com/team/catalog.git\n",
            "    ref: '  '\n",
            "    file: narsor-set.yaml\n",
            "  alpha: {url: u, file: f.yaml}\n",
        ));

        assert!(parsed.problems().is_empty(), "{:?}", parsed.problems());
        let prefixes: Vec<&str> = parsed.sets.iter().map(|set| set.prefix.as_str()).collect();
        assert_eq!(prefixes, ["zeta", "alpha"]);
        assert_eq!(parsed.sets[0].git_ref, None);
        assert_eq!(parsed.sets[0].secret, None);
    }

    #[test]
    fn a_bad_registration_entry_is_a_problem_named_by_its_key() {
        let long = "a".repeat(MAX_SET_PREFIX_LEN + 1);
        for key in ["Team", "-x", long.as_str()] {
            let parsed = registrations(&format!(
                "sets:\n  team: {{url: u, file: f.yaml}}\n  '{key}': {{url: u, file: f.yaml}}\n"
            ));
            let problems = parsed.problems();
            assert_eq!(problems.len(), 1, "{key}: {problems:?}");
            assert!(
                problems[0].starts_with(&format!("sets.{key}: prefix:")),
                "{key}: {problems:?}"
            );
        }

        let blank =
            registrations("sets:\n  team: {url: ' ', file: '', secret: '../token'}\n").problems();
        assert_eq!(blank.len(), 3, "{blank:?}");
        assert!(blank
            .iter()
            .all(|problem| problem.starts_with("sets.team: ")));
    }

    #[test]
    fn the_prefix_of_the_owners_catalog_is_reserved() {
        let parsed = registrations(
            "sets:\n  team: {url: u, file: f.yaml}\n  local: {url: u, file: f.yaml}\n",
        );

        let problems = parsed.problems();

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("sets.local: prefix:"),
            "{problems:?}"
        );
        assert!(problems[0].contains("reserved"), "{problems:?}");
    }

    #[test]
    fn local_file_mappings_read_and_write_back_in_map_form() {
        let text = concat!(
            "sets:\n",
            "  team:\n",
            "    url: u\n",
            "    file: f.yaml\n",
            "    local_files:\n",
            "      claude-home:\n",
            "        agents: ~/.claude/AGENTS.md\n",
            "        skills: /home/me/skills\n",
        );

        let parsed = registrations(text);

        assert!(parsed.problems().is_empty(), "{:?}", parsed.problems());
        let mapped = &parsed.sets[0].local_files["claude-home"];
        assert_eq!(mapped["agents"], "~/.claude/AGENTS.md");
        assert_eq!(mapped["skills"], "/home/me/skills");
        let written = serde_yaml::to_string(&parsed).unwrap();
        assert_eq!(registrations(&written), parsed);
        // An entry stored before the mappings existed still reads.
        let stored: RegisteredSet =
            serde_json::from_str(r#"{"prefix":"team","url":"u","file":"f.yaml"}"#).unwrap();
        assert!(stored.local_files.is_empty());
    }

    #[test]
    fn a_local_path_that_is_not_absolute_or_below_home_is_a_problem_named_by_its_key() {
        for path in ["relative/x", "~x", "''"] {
            let parsed = registrations(&format!(
                "sets:\n  team: {{url: u, file: f.yaml, local_files: {{claude-home: {{agents: {path}}}}}}}\n"
            ));

            let problems = parsed.problems();

            assert!(
                problems.len() == 1
                    && problems[0].starts_with("sets.team: local_files.claude-home.agents: "),
                "{path}: {problems:?}"
            );
        }
    }

    #[test]
    fn only_one_slash_between_two_parts_is_a_qualified_name() {
        assert_eq!(split_qualified("team/review"), Some(("team", "review")));
        for name in ["review", "team/", "/review", "a/b/c"] {
            assert_eq!(split_qualified(name), None, "{name}");
        }

        let plain = |value: &str| name_like_problem(value, false);
        assert_eq!(qualified_name_problem("team/review", plain), None);
        assert_eq!(qualified_name_problem("review", plain), None);
        for name in ["Team/review", "team/re.view", "a/b/c"] {
            assert!(qualified_name_problem(name, plain).is_some(), "{name}");
        }
    }
}
