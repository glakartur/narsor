//! Reading the configuration file: every value, or every error.
//!
//! # Why this parses in two phases
//!
//! Phase one deserializes the file into a plain [`serde_yaml::Mapping`] —
//! nothing typed, nothing rejected. Phase two walks that mapping against the
//! registry in [`super::settings`], checking each key and each value on its
//! own and collecting *all* the complaints into one deterministically ordered
//! list.
//!
//! The obvious alternative — a typed struct with `#[serde(deny_unknown_fields)]`,
//! which is the house rule in [`crate::workflow::schema`] — is a trap here. It
//! aborts deserialization at the first unknown key, so a file with two
//! mistakes reports one, and a file whose only mistake is an unknown key never
//! produces a mapping at all. An unknown key is precisely the case `config
//! show` exists to diagnose (D-D, D-E), so it has to survive into phase two.
//! The same guarantee the house rule gives is obtained here by comparing the
//! key set against the registry.
//!
//! Reporting every violation at once, in a fixed order, is the rule
//! [`crate::workflow::validator`] already follows.
//!
//! # What stops the read before any of that
//!
//! A file over [`MAX_FILE_BYTES`], or one that is not UTF-8, is refused with a
//! named error. The size limit is not paranoia: YAML has anchors and aliases,
//! so a small file on a mounted volume can expand into a large document in
//! memory — on the start of *every* subcommand (D-L). R5 allows a refusal, so
//! this refuses rather than letting the expansion happen.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use narsor_protocol::controller::MAX_CONCURRENT_TASKS_LIMIT;
use narsor_protocol::harness::HARNESSES;
use narsor_protocol::identifier::BackendId;

use super::scope::Scope;
use super::settings::{
    self, Section, SettingKey, SettingValue, EFFORT_SCALE, LOG_LEVELS, MAX_SLOT_PERIOD_SECS,
    MODEL_TIERS, NO_LIMIT,
};

/// The largest configuration file that will be parsed.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The byte-order mark, which an editor on another platform may leave behind.
const BOM: char = '\u{feff}';

/// What one file said, key by key.
///
/// A key the file does not mention is simply absent: this type says what the
/// *file* provides, and turning absence into a built-in value is the job of
/// the layer above (see [`super::resolve`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileValues {
    values: BTreeMap<SettingKey, SettingValue>,
}

impl FileValues {
    /// The value the file gives this setting, if it gives one.
    pub fn get(&self, key: SettingKey) -> Option<&SettingValue> {
        self.values.get(&key)
    }

    /// Whether the file set nothing at all — an empty file, or one with
    /// nothing but comments (D-H).
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Everything that can be wrong with a configuration file.
///
/// Every variant names the file, because a message that does not is useless
/// to an operator holding three of them.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// The file could not be read.
    #[error("Could not read configuration file '{path}': {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },

    /// The file is bigger than the limit.
    #[error(
        "Configuration file '{path}' is {bytes} bytes, over the {limit} byte limit; \
         it was not parsed."
    )]
    TooLarge {
        /// The file.
        path: PathBuf,
        /// Its size.
        bytes: u64,
        /// The limit it passed.
        limit: u64,
    },

    /// The bytes are not UTF-8.
    ///
    /// Its own message because the one the system produces for the same
    /// situation reads like a permission problem.
    #[error("Configuration file '{path}' is not valid UTF-8 text.")]
    NotUtf8 {
        /// The file.
        path: PathBuf,
    },

    /// The YAML does not parse.
    ///
    /// The line and the column come from `serde_yaml`'s own message, which is
    /// why `{source}` is kept in the format rather than flattened into a
    /// string earlier.
    #[error("Could not parse configuration file '{path}': {source}")]
    Syntax {
        /// The file.
        path: PathBuf,
        /// The parser's complaint, with the location.
        #[source]
        source: serde_yaml::Error,
    },

    /// The document is something other than a mapping of settings.
    #[error("Configuration file '{path}' must be a mapping of settings, not {found}.")]
    NotAMapping {
        /// The file.
        path: PathBuf,
        /// What was found instead.
        found: String,
    },

    /// A key inside a read section that no setting answers to.
    ///
    /// The list of paths that *would* have been accepted is derived from the
    /// registry when the message is rendered, rather than carried: it is the
    /// same list every time, and carrying it would allocate it once per
    /// offending key.
    #[error(
        "Configuration file '{path}' sets unknown key '{key}'; known keys of this section \
         are: {}.",
        known_keys(key)
    )]
    UnknownKey {
        /// The file.
        path: PathBuf,
        /// The full dotted path as written.
        key: String,
    },

    /// A known key whose value does not fit, or a group of settings written
    /// as something other than a mapping.
    #[error("Configuration file '{path}', key '{key}': {message}")]
    BadValue {
        /// The file.
        path: PathBuf,
        /// The key.
        key: String,
        /// What is wrong with the value.
        message: String,
    },
}

impl FileError {
    /// The file the message is about.
    pub fn path(&self) -> &Path {
        match self {
            FileError::Read { path, .. }
            | FileError::TooLarge { path, .. }
            | FileError::NotUtf8 { path }
            | FileError::Syntax { path, .. }
            | FileError::NotAMapping { path, .. }
            | FileError::UnknownKey { path, .. }
            | FileError::BadValue { path, .. } => path,
        }
    }

    /// The full dotted path the message is about, for the errors that have
    /// one.
    ///
    /// This is what lets `config show` mark the offending row rather than
    /// printing the complaint beside the table.
    pub fn key(&self) -> Option<&str> {
        match self {
            FileError::UnknownKey { key, .. } | FileError::BadValue { key, .. } => Some(key),
            _ => None,
        }
    }
}

/// What one file yielded: the values that held up, and every complaint.
///
/// Both, rather than one or the other, because `config show` prints the rows
/// that are fine beside the rows that are not (D-D) — a key the operator got
/// right is still in force, and hiding it would make the table lie.
#[derive(Debug, Default)]
pub struct ParsedFile {
    /// Every value that held up.
    pub values: FileValues,
    /// Every complaint, sorted by key.
    pub errors: Vec<FileError>,
}

impl ParsedFile {
    /// Nothing wrong with it.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// The values, if there is nothing to complain about.
    pub fn into_result(self) -> Result<FileValues, Vec<FileError>> {
        if self.errors.is_empty() {
            Ok(self.values)
        } else {
            Err(self.errors)
        }
    }

    /// A whole-file failure: nothing could be read at all.
    fn failed(error: FileError) -> Self {
        Self {
            errors: vec![error],
            ..Self::default()
        }
    }
}

/// Reads and parses one configuration file, visiting only what `scope` reads.
pub fn load(path: &Path, scope: &Scope) -> ParsedFile {
    // Opened once and then asked its own size: the check has to come before
    // the read — using the length of what was read would mean holding an
    // oversized file in memory to discover it was oversized — but the size of
    // an open handle costs no second lookup of the path.
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(source) => {
            return ParsedFile::failed(FileError::Read {
                path: path.to_path_buf(),
                source,
            })
        }
    };

    match file.metadata() {
        Ok(metadata) if metadata.len() > MAX_FILE_BYTES => {
            return ParsedFile::failed(FileError::TooLarge {
                path: path.to_path_buf(),
                bytes: metadata.len(),
                limit: MAX_FILE_BYTES,
            })
        }
        Ok(_) => {}
        Err(source) => {
            return ParsedFile::failed(FileError::Read {
                path: path.to_path_buf(),
                source,
            })
        }
    }

    let mut bytes = Vec::new();
    if let Err(source) = file.read_to_end(&mut bytes) {
        return ParsedFile::failed(FileError::Read {
            path: path.to_path_buf(),
            source,
        });
    }

    let contents = match String::from_utf8(bytes) {
        Ok(contents) => contents,
        Err(_) => {
            return ParsedFile::failed(FileError::NotUtf8 {
                path: path.to_path_buf(),
            })
        }
    };

    parse(path, &contents, scope)
}

/// Parses the text of a configuration file.
///
/// Separate from [`load`] so that the two phases can be exercised without a
/// filesystem; `path` is carried only to name the file in the messages.
///
/// Only the sections of `scope` are walked, plus its extra settings, each
/// read as a single leaf. Unknown roots and roots outside the scope are
/// skipped without a word (R5, R12): they belong to another binary, to a
/// later version, or to nobody.
pub fn parse(path: &Path, contents: &str, scope: &Scope) -> ParsedFile {
    let contents = contents.strip_prefix(BOM).unwrap_or(contents);

    // Phase one: no types, no rejections — just the document.
    let document: serde_yaml::Value = match serde_yaml::from_str(contents) {
        Ok(document) => document,
        Err(source) => {
            return ParsedFile::failed(FileError::Syntax {
                path: path.to_path_buf(),
                source,
            })
        }
    };

    let mapping = match document {
        // An empty file, or one holding nothing but comments, parses to null
        // and means "every value built in" (D-H). That is a statement, not an
        // absence, and `config show` still reports the file as the one in
        // force.
        serde_yaml::Value::Null => serde_yaml::Mapping::new(),
        serde_yaml::Value::Mapping(mapping) => mapping,
        other => {
            return ParsedFile::failed(FileError::NotAMapping {
                path: path.to_path_buf(),
                found: describe(&other),
            })
        }
    };

    // Phase two: every scoped key against the registry, every value on its
    // own, and every complaint collected rather than the first one raised.
    let mut walk = Walk {
        path,
        values: BTreeMap::new(),
        errors: Vec::new(),
    };

    for (raw_key, raw_value) in &mapping {
        let Some(section) = raw_key.as_str().and_then(Section::from_name) else {
            continue;
        };
        if scope.includes_section(section) {
            walk.node(section.name().to_string(), raw_value);
            continue;
        }
        for extra in scope
            .extra()
            .iter()
            .filter(|extra| extra.section() == section)
        {
            if let Some(raw) = leaf(raw_value, extra) {
                walk.leaf(*extra, raw);
            }
        }
    }

    let Walk {
        values, mut errors, ..
    } = walk;

    // Sorted by path so that the same file always produces the same report,
    // whatever order the document happened to use.
    errors.sort_by(|left, right| {
        left.key()
            .unwrap_or_default()
            .cmp(right.key().unwrap_or_default())
    });

    ParsedFile {
        values: FileValues { values },
        errors,
    }
}

/// The values and complaints collected while walking the tree.
struct Walk<'a> {
    path: &'a Path,
    values: BTreeMap<SettingKey, SettingValue>,
    errors: Vec<FileError>,
}

impl Walk<'_> {
    /// One node of a read section: a setting, a group of settings, or a key
    /// nobody answers to.
    ///
    /// The walk stops at the first path that names a setting and hands the
    /// raw value over whole, so a setting that takes a mapping
    /// (`runner.agent_args`) is not mistaken for a group.
    fn node(&mut self, key: String, raw: &serde_yaml::Value) {
        if let Some(setting) = SettingKey::from_key(&key) {
            self.leaf(setting, raw);
            return;
        }
        match raw {
            // `server:` with nothing below it sets nothing.
            serde_yaml::Value::Null => {}
            serde_yaml::Value::Mapping(children) => {
                for (raw_child, raw_value) in children {
                    let child = match raw_child.as_str() {
                        Some(name) => format!("{key}.{name}"),
                        None => format!("{key}.{}", describe(raw_child)),
                    };
                    if SettingKey::from_key(&child).is_some()
                        || SettingKey::is_group(&child)
                        || settings::is_removed_group(&child)
                    {
                        self.node(child, raw_value);
                    } else if settings::REMOVED_KEYS.contains(&child.as_str()) {
                        // A removed key is ignored silently.
                    } else {
                        self.errors.push(FileError::UnknownKey {
                            path: self.path.to_path_buf(),
                            key: child,
                        });
                    }
                }
            }
            other => self.errors.push(FileError::BadValue {
                path: self.path.to_path_buf(),
                key,
                message: format!(
                    "a mapping of settings was expected, but {} was found",
                    describe(other)
                ),
            }),
        }
    }

    /// One setting's raw value, validated.
    fn leaf(&mut self, setting: SettingKey, raw: &serde_yaml::Value) {
        match value_of(setting, raw) {
            Ok(value) => {
                self.values.insert(setting, value);
            }
            Err(message) => self.errors.push(FileError::BadValue {
                path: self.path.to_path_buf(),
                key: setting.key().to_string(),
                message,
            }),
        }
    }
}

/// The raw value of one setting inside its section, if the file writes it.
///
/// Used for the extra settings of a scope, whose section is not walked: a
/// group on the way that is not a mapping simply holds no such setting; the
/// binary that owns the section reports it.
fn leaf<'a>(section: &'a serde_yaml::Value, setting: &SettingKey) -> Option<&'a serde_yaml::Value> {
    setting
        .segments()
        .skip(1)
        .try_fold(section, |node, segment| node.as_mapping()?.get(segment))
}

/// Every path of the section `key` belongs to, in registry order, ready to
/// print.
fn known_keys(key: &str) -> String {
    let section = key.split('.').next().unwrap_or_default();
    let known: Vec<&str> = SettingKey::ALL
        .iter()
        .filter(|setting| setting.section().name() == section)
        .map(|setting| setting.key())
        .collect();
    if known.is_empty() {
        return "(none)".to_string();
    }
    known.join(", ")
}

/// Validates one value against the setting it was written under.
///
/// The `Err` is the sentence that goes after "key 'x': ", so it names what was
/// expected rather than only what was found.
fn value_of(setting: SettingKey, raw: &serde_yaml::Value) -> Result<SettingValue, String> {
    // The shapes YAML offers that text does not: an explicit null and a bare
    // integer, both of which a duration accepts.
    if setting.is_duration() {
        if raw.is_null() {
            return no_limit_value(setting);
        }
        if let Some(seconds) = raw.as_u64() {
            return duration_value(setting, seconds);
        }
    }

    // A list may be written as a YAML sequence of texts; it is held as the
    // same comma-separated text the environment variable carries, so both
    // are validated by one path.
    if setting.is_list() {
        if let Some(items) = raw.as_sequence() {
            let texts = items.iter().map(text_of).collect::<Result<Vec<_>, _>>()?;
            return value_from_text(setting, &texts.join(","));
        }
    }

    if setting == SettingKey::AgentArgs {
        return agent_args_value(raw);
    }

    if setting.is_bool() {
        if let Some(flag) = raw.as_bool() {
            return value_from_text(setting, &flag.to_string());
        }
    }

    if setting == SettingKey::MaxConcurrentTasks {
        if let Some(number) = raw.as_u64() {
            return value_from_text(setting, &number.to_string());
        }
    }

    value_from_text(setting, &text_of(raw)?)
}

/// The `agent_args` mapping — harness name to a list of arguments — held as
/// YAML text, the text the environment variable carries too. Each list
/// entry is one argument, whatever characters it holds; an empty mapping is
/// "not set".
fn agent_args_value(raw: &serde_yaml::Value) -> Result<SettingValue, String> {
    let mapping = match raw {
        serde_yaml::Value::Null => return Ok(SettingValue::Text(String::new())),
        serde_yaml::Value::Mapping(mapping) => mapping,
        other => {
            return Err(format!(
                "a mapping of harness name to a list of arguments was expected, \
                 like '{{ claude: [--flag] }}', but {} was found",
                describe(other)
            ))
        }
    };
    let mut args = super::settings::AgentArgs::new();
    for (name, list) in mapping {
        let name = text_of(name)?;
        let key = super::settings::agent_args_key(&name).ok_or_else(|| {
            let supported: Vec<_> = HARNESSES.iter().map(|harness| harness.short_name).collect();
            format!(
                "unknown agent harness '{name}'; supported harnesses are: {}",
                supported.join(", ")
            )
        })?;
        let items = list.as_sequence().ok_or_else(|| {
            format!(
                "the arguments of '{name}' were expected as a list, but {} was found",
                describe(list)
            )
        })?;
        let entries = items
            .iter()
            .map(|item| match item {
                // `--max-turns 5` reads naturally unquoted.
                serde_yaml::Value::Number(number) => Ok(number.to_string()),
                other => text_of(other),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if args.insert(key.to_string(), entries).is_some() {
            return Err(format!("the harness '{name}' is listed more than once"));
        }
    }
    args.retain(|_, entries| !entries.is_empty());
    if args.is_empty() {
        return Ok(SettingValue::Text(String::new()));
    }
    Ok(SettingValue::Text(
        serde_yaml::to_string(&args).expect("a map of text lists is valid YAML"),
    ))
}

/// The entries of a comma-separated list setting, trimmed, empties dropped.
pub fn split_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Validates one value written as text.
///
/// Shared with [`super::resolve`], so that a setting given in the environment
/// is held to exactly the same contract as the same setting given in the file
/// — R6 asks for the two to be interchangeable, and they are only
/// interchangeable if they are validated alike.
pub fn value_from_text(setting: SettingKey, text: &str) -> Result<SettingValue, String> {
    match setting {
        SettingKey::GlobalRoot
        | SettingKey::CatalogDir
        | SettingKey::StateDir
        | SettingKey::WorkDir
        | SettingKey::ClientCatalog => {
            if text.trim().is_empty() {
                return Err("a directory path was expected, but the value is empty".to_string());
            }
            Ok(SettingValue::Path(PathBuf::from(expand_home(text)?)))
        }

        SettingKey::AgentHarness => {
            if HARNESSES.iter().any(|harness| harness.id == text) {
                Ok(SettingValue::Text(text.to_string()))
            } else {
                let supported: Vec<_> = HARNESSES.iter().map(|harness| harness.id).collect();
                Err(format!(
                    "unknown agent harness '{text}'; supported harnesses are: {}",
                    supported.join(", ")
                ))
            }
        }

        SettingKey::ClientImageCheckInterval
            if text.trim().eq_ignore_ascii_case(settings::IMAGE_CHECK_OFF) =>
        {
            Ok(SettingValue::Duration(None))
        }

        SettingKey::TuiRefreshInterval
        | SettingKey::ClientImageCheckInterval
        | SettingKey::SlotReleaseGrace
        | SettingKey::SlotReleaseReadExtension
        | SettingKey::SlotReaderIdle
        | SettingKey::UsageWaitRetry
        | SettingKey::UsageWaitMargin => {
            // The spelled-out word means "no limit" (for the refresh: no
            // periodic read at all; for the image: never check again), so a
            // value inherited from /etc/narsor/ can be revoked and not only
            // replaced. A slot period refuses it.
            if text.trim().eq_ignore_ascii_case(NO_LIMIT) {
                return no_limit_value(setting);
            }
            let seconds = super::duration::parse_duration(text).map_err(|error| {
                if setting.is_slot_period() {
                    error.to_string()
                } else {
                    format!("{error}; or '{NO_LIMIT}' for no limit at all")
                }
            })?;
            duration_value(setting, seconds)
        }

        SettingKey::DefaultProfile => BackendId::parse(text)
            .map(|_| SettingValue::Text(text.to_string()))
            // The same character set as a backend id; only the word differs.
            .map_err(|error| error.to_string().replacen("backend", "profile", 1)),

        SettingKey::ServerMode => one_of(
            text,
            "server mode",
            &[settings::SERVER_MODE_TRUSTED, settings::SERVER_MODE_NETWORK],
        ),

        // Empty text is "not set" (see `SettingKey::built_in`).
        SettingKey::ServerController if text.trim().is_empty() => {
            Ok(SettingValue::Text(String::new()))
        }
        SettingKey::ServerController => one_of(
            text,
            "server controller",
            &[
                settings::SERVER_CONTROLLER_LOCAL,
                settings::SERVER_CONTROLLER_EXTERNAL,
            ],
        ),

        SettingKey::TlsTermination => one_of(
            text,
            "TLS termination",
            &[
                settings::TLS_TERMINATION_NONE,
                settings::TLS_TERMINATION_PROXY,
            ],
        ),

        // Empty text is "no internal listener".
        SettingKey::ServerInternalBind if text.trim().is_empty() => {
            Ok(SettingValue::Text(String::new()))
        }
        SettingKey::ServerBind | SettingKey::WebBind | SettingKey::ServerInternalBind => {
            super::security_validation::parse_bind(text)
                .map(|_| SettingValue::Text(text.trim().to_string()))
        }

        SettingKey::WebUpstream => {
            let upstream = text.trim();
            if upstream == settings::WEB_UPSTREAM_LOCAL
                || upstream.starts_with("https://")
                || upstream.starts_with("http://")
            {
                Ok(SettingValue::Text(upstream.to_string()))
            } else {
                Err(format!(
                    "'{}' (the local daemon) or the server's URL (https://…) was expected, but \
                     '{upstream}' was found",
                    settings::WEB_UPSTREAM_LOCAL
                ))
            }
        }

        // Empty text is "not set": the local daemon.
        SettingKey::ClientServer if text.trim().is_empty() => Ok(SettingValue::Text(String::new())),
        SettingKey::ClientServer => {
            super::security_validation::normalize_server_url(text).map(SettingValue::Text)
        }

        // Empty text is "not set". A prefix never carries credentials: the
        // push signs in with the user's own `docker login`.
        SettingKey::ClientImageRegistry => {
            let prefix = text.trim().trim_end_matches('/');
            if prefix.contains('@')
                || prefix
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                Err(format!(
                    "a registry and path like 'registry.example/team' was expected, without \
                     credentials or spaces, but '{}' was found",
                    prefix.escape_default()
                ))
            } else {
                Ok(SettingValue::Text(prefix.to_string()))
            }
        }

        SettingKey::WebToken => one_of(
            text,
            "web token mode",
            &[settings::WEB_TOKEN_SERVER, settings::WEB_TOKEN_PASSTHROUGH],
        ),

        SettingKey::OidcIssuer => {
            if text.trim().is_empty() {
                return Ok(SettingValue::Text(String::new()));
            }
            super::security_validation::parse_issuer(text)
                .map(|_| SettingValue::Text(text.trim().to_string()))
        }

        SettingKey::OidcAudience | SettingKey::OwnerSubject | SettingKey::OwnerValue => {
            Ok(SettingValue::Text(text.trim().to_string()))
        }

        SettingKey::OwnerClaim => {
            let claim = text.trim();
            if claim.is_empty() {
                return Err(format!(
                    "a token claim name was expected (for example '{}' or 'email')",
                    settings::DEFAULT_OWNER_CLAIM
                ));
            }
            Ok(SettingValue::Text(claim.to_string()))
        }

        SettingKey::OwnerMatch => one_of(
            text,
            "owner match mode",
            &[
                settings::OWNER_MATCH_FIRST_BINDING,
                settings::OWNER_MATCH_EVERY_REQUEST,
            ],
        ),

        SettingKey::AgentArgs => {
            if text.trim().is_empty() {
                return Ok(SettingValue::Text(String::new()));
            }
            let raw: serde_yaml::Value = serde_yaml::from_str(text).map_err(|error| {
                format!("a mapping like '{{ claude: [--flag] }}' was expected: {error}")
            })?;
            agent_args_value(&raw)
        }

        SettingKey::MaxConcurrentTasks => {
            let written = text.trim();
            if written.is_empty() || written.eq_ignore_ascii_case(NO_LIMIT) {
                return Ok(SettingValue::Text(String::new()));
            }
            match written.parse::<u32>() {
                Ok(limit) if (1..=MAX_CONCURRENT_TASKS_LIMIT).contains(&limit) => {
                    Ok(SettingValue::Text(limit.to_string()))
                }
                _ => Err(format!(
                    "a number of tasks between 1 and {MAX_CONCURRENT_TASKS_LIMIT} was expected, \
                     or '{NO_LIMIT}', but '{written}' was found"
                )),
            }
        }

        SettingKey::ConductorModel => {
            let written = text.trim();
            if written.is_empty() || MODEL_TIERS.contains(&written) {
                Ok(SettingValue::Text(written.to_string()))
            } else {
                Err(format!(
                    "a model tier ({}) was expected, or nothing for the harness's default, \
                     but '{written}' was found",
                    MODEL_TIERS.join(", ")
                ))
            }
        }

        SettingKey::ConductorEffort => {
            let written = text.trim();
            if written.is_empty() || EFFORT_SCALE.contains(&written) {
                Ok(SettingValue::Text(written.to_string()))
            } else {
                Err(format!(
                    "an effort ({}) was expected, or nothing for the harness's default, \
                     but '{written}' was found",
                    EFFORT_SCALE.join(", ")
                ))
            }
        }

        SettingKey::TrustedProxies => {
            let items = split_list(text);
            for item in &items {
                super::security_validation::parse_proxy(item)?;
            }
            Ok(SettingValue::Text(items.join(",")))
        }

        SettingKey::CorsAllowedOrigins => {
            let items = split_list(text);
            for item in &items {
                super::security_validation::parse_origin(item)?;
            }
            Ok(SettingValue::Text(items.join(",")))
        }

        SettingKey::OidcClientId => {
            let written = text.trim();
            if written
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(format!(
                    "'{}' is not a client id (no spaces or control characters)",
                    written.escape_default()
                ));
            }
            Ok(SettingValue::Text(written.to_string()))
        }

        SettingKey::OidcClientScopes => {
            let items = split_list(text);
            let mut scopes = Vec::with_capacity(items.len());
            for item in &items {
                scopes.push(super::security_validation::parse_scope(item)?);
            }
            Ok(SettingValue::Text(scopes.join(",")))
        }

        SettingKey::OidcClientExtraParams => {
            let items = split_list(text);
            let mut keys = std::collections::BTreeSet::new();
            for item in &items {
                let (key, _) = super::security_validation::parse_extra_param(item)?;
                if !keys.insert(key.clone()) {
                    return Err(format!("the parameter '{key}' is listed twice"));
                }
            }
            Ok(SettingValue::Text(items.join(",")))
        }

        SettingKey::OidcClientRedirectUri => {
            if text.trim().is_empty() {
                return Ok(SettingValue::Text(String::new()));
            }
            super::security_validation::parse_redirect_uri(text).map(SettingValue::Text)
        }

        SettingKey::LocalWorkspaceRoots | SettingKey::LocalControllerWorkspaceRoots => {
            let items = split_list(text);
            let mut roots = Vec::with_capacity(items.len());
            for item in &items {
                let root = expand_home(item)?;
                if !std::path::Path::new(&root).is_absolute() {
                    return Err(format!(
                        "'{item}' is not an absolute path; list absolute directories"
                    ));
                }
                roots.push(root);
            }
            Ok(SettingValue::Text(roots.join(",")))
        }

        SettingKey::LocalHome => one_of(text, "local HOME mode", &settings::LOCAL_HOME_MODES),

        SettingKey::LocalMode => one_of(text, "local work mode", &settings::LOCAL_MODES),

        SettingKey::LocalEngine => one_of(text, "container engine", &settings::LOCAL_ENGINES),

        SettingKey::LocalRemoteRepositories => one_of(
            text,
            "remote repository mode",
            &settings::REMOTE_REPOSITORY_MODES,
        ),

        SettingKey::ObserverEnabled
        | SettingKey::ObserverInsecureSameUser
        | SettingKey::LocalInsecureProcessMode
        | SettingKey::WebImageCheck => one_of(text, "boolean", &["false", "true"]),

        SettingKey::ObserverServerUrl => {
            let written = text.trim();
            if written.is_empty()
                || written.starts_with("http://")
                || written.starts_with("https://")
            {
                Ok(SettingValue::Text(
                    written.trim_end_matches('/').to_string(),
                ))
            } else {
                Err(format!(
                    "an http:// or https:// URL was expected, or nothing for the server's own \
                     address, but '{written}' was found"
                ))
            }
        }

        SettingKey::ObserverSecretsDir => {
            let written = text.trim();
            let dir = expand_home(written)?;
            if !dir.is_empty() && !std::path::Path::new(&dir).is_absolute() {
                return Err(format!(
                    "'{written}' is not an absolute path; name the directory absolutely, or \
                     leave it empty for the default directory below server.state"
                ));
            }
            Ok(SettingValue::Text(dir))
        }

        SettingKey::ObserverPlacement => {
            let written = text.trim();
            if written.is_empty() {
                Ok(SettingValue::Text(String::new()))
            } else {
                one_of(
                    written,
                    "observer worker placement",
                    &settings::OBSERVER_PLACEMENTS,
                )
            }
        }

        SettingKey::ObserverScriptUser => {
            let written = text.trim();
            if written
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(format!("'{written}' is not a system user name"));
            }
            Ok(SettingValue::Text(written.to_string()))
        }

        SettingKey::BootstrapEnrollmentName => Ok(SettingValue::Text(text.trim().to_string())),

        SettingKey::BootstrapEnrollmentCodeFile | SettingKey::GatewaySecretFile => {
            let written = text.trim();
            let file = expand_home(written)?;
            if !file.is_empty() && !std::path::Path::new(&file).is_absolute() {
                return Err(format!(
                    "'{written}' is not an absolute path; name the file absolutely, or leave it \
                     empty"
                ));
            }
            Ok(SettingValue::Text(file))
        }

        SettingKey::LocalControllerCatalog => {
            let written = text.trim();
            let dir = expand_home(written)?;
            if !dir.is_empty() && !std::path::Path::new(&dir).is_absolute() {
                return Err(format!(
                    "'{written}' is not an absolute path; name the catalogue directory \
                     absolutely, or leave it empty for the server's"
                ));
            }
            Ok(SettingValue::Text(dir))
        }

        SettingKey::LocalCodexHome
        | SettingKey::LocalClaudeConfigDir
        | SettingKey::LocalClaudeProfileSource => {
            let written = text.trim();
            let dir = expand_home(written)?;
            if !dir.is_empty() && !std::path::Path::new(&dir).is_absolute() {
                return Err(format!(
                    "'{written}' is not an absolute path; name the directory absolutely, \
                     or leave it empty for the harness's own"
                ));
            }
            Ok(SettingValue::Text(dir))
        }

        SettingKey::LogLevel => {
            let level = text.trim().to_lowercase();
            if LOG_LEVELS.contains(&level.as_str()) {
                Ok(SettingValue::Text(level))
            } else {
                Err(format!(
                    "unknown logging level '{text}'; allowed levels are: {}",
                    LOG_LEVELS.join(", ")
                ))
            }
        }
    }
}

/// A path setting with a leading `~` spelled out against `$HOME`.
///
/// No shell reads a configuration file or an environment variable, so nobody
/// else expands the `~`; left alone it would be the name of a directory under
/// the working directory.
fn expand_home(text: &str) -> Result<String, String> {
    expand_home_with(text, std::env::var_os("HOME").as_deref())
}

/// [`expand_home`] with `$HOME` passed in, so a test needs no process state.
///
/// Only `~` and `~/…` are expanded. `~user` and a `~` inside the path are
/// ordinary text.
fn expand_home_with(text: &str, home: Option<&std::ffi::OsStr>) -> Result<String, String> {
    let rest = match text {
        "~" => "",
        _ => match text.strip_prefix("~/") {
            Some(rest) => rest,
            None => return Ok(text.to_string()),
        },
    };
    let home = home
        .and_then(std::ffi::OsStr::to_str)
        .filter(|home| !home.is_empty())
        .ok_or_else(|| {
            format!("'{text}' starts with '~', but $HOME is not set to a usable path")
        })?;
    if rest.is_empty() {
        return Ok(home.to_string());
    }
    Ok(Path::new(home).join(rest).to_string_lossy().into_owned())
}

/// One word out of a closed set, compared without regard to case.
fn one_of(text: &str, what: &str, allowed: &[&str]) -> Result<SettingValue, String> {
    let word = text.trim().to_lowercase();
    if allowed.contains(&word.as_str()) {
        Ok(SettingValue::Text(word))
    } else {
        Err(format!(
            "unknown {what} '{text}'; allowed values are: {}",
            allowed.join(", ")
        ))
    }
}

/// A duration in seconds, checked against what its setting can live with.
///
/// A refresh interval of zero would have the interface re-read the daemon on
/// every redraw; `none` is the way to turn the periodic read off.
fn duration_value(setting: SettingKey, seconds: u64) -> Result<SettingValue, String> {
    if setting.is_slot_period() && !(1..=MAX_SLOT_PERIOD_SECS).contains(&seconds) {
        return Err(slot_period_problem(setting, &format!("{seconds}s")));
    }
    if setting == SettingKey::TuiRefreshInterval && seconds == 0 {
        return Err(format!(
            "the refresh interval must be at least one second; or '{NO_LIMIT}' to turn \
             the periodic refresh off"
        ));
    }
    Ok(SettingValue::Duration(Some(seconds)))
}

/// "No limit" (`none`, or an explicit null in the file): a slot-release or
/// usage-wait period has to have one.
fn no_limit_value(setting: SettingKey) -> Result<SettingValue, String> {
    if setting.is_slot_period() {
        return Err(slot_period_problem(setting, NO_LIMIT));
    }
    Ok(SettingValue::Duration(None))
}

fn slot_period_problem(setting: SettingKey, found: &str) -> String {
    format!("{setting} must be between 1 and {MAX_SLOT_PERIOD_SECS} seconds, not {found}")
}

/// The value as text, or a complaint naming what was found instead.
fn text_of(raw: &serde_yaml::Value) -> Result<String, String> {
    raw.as_str()
        .map(ToString::to_string)
        .ok_or_else(|| format!("a text value was expected, but {} was found", describe(raw)))
}

/// A word for what a YAML value is, for a message about the wrong shape.
fn describe(value: &serde_yaml::Value) -> String {
    match value {
        serde_yaml::Value::Null => "nothing".to_string(),
        serde_yaml::Value::Bool(_) => "a true/false value".to_string(),
        serde_yaml::Value::Number(_) => "a number".to_string(),
        serde_yaml::Value::String(text) => format!("the text '{text}'"),
        serde_yaml::Value::Sequence(_) => "a list".to_string(),
        serde_yaml::Value::Mapping(_) => "a mapping".to_string(),
        serde_yaml::Value::Tagged(_) => "a tagged value".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH_SETTINGS: [SettingKey; 3] = [
        SettingKey::CatalogDir,
        SettingKey::StateDir,
        SettingKey::WorkDir,
    ];

    fn home() -> Option<&'static std::ffi::OsStr> {
        Some(std::ffi::OsStr::new("/home/artur"))
    }

    #[test]
    fn a_leading_tilde_is_spelled_out_against_home() {
        assert_eq!(
            expand_home_with("~/blebleble", home()).unwrap(),
            "/home/artur/blebleble"
        );
        assert_eq!(expand_home_with("~", home()).unwrap(), "/home/artur");
    }

    #[test]
    fn only_a_leading_tilde_of_the_current_user_is_expanded() {
        for text in ["~artur/x", "/srv/~/x", "./~/x", "~x", "/abs"] {
            assert_eq!(expand_home_with(text, home()).unwrap(), text);
        }
    }

    #[test]
    fn a_tilde_without_a_usable_home_is_refused() {
        assert!(expand_home_with("~/x", None).is_err());
        assert!(expand_home_with("~/x", Some(std::ffi::OsStr::new(""))).is_err());
        // Nothing to expand, so nothing needs $HOME.
        assert_eq!(expand_home_with("/abs", None).unwrap(), "/abs");
    }

    #[test]
    fn a_root_home_does_not_double_the_slash() {
        let root = Some(std::ffi::OsStr::new("/"));
        assert_eq!(expand_home_with("~/x", root).unwrap(), "/x");
        assert_eq!(expand_home_with("~", root).unwrap(), "/");
    }

    #[test]
    fn a_directory_written_with_a_tilde_never_stays_relative() {
        for setting in PATH_SETTINGS {
            // Without $HOME a refusal is the right answer; what must never
            // happen is a `~` kept as the name of a directory under the
            // working directory.
            if let Ok(value) = value_from_text(setting, "~/blebleble") {
                let path = value.as_path().expect("a root is a path");
                assert!(
                    path.is_absolute(),
                    "{} kept '{}' relative",
                    setting.key(),
                    path.display()
                );
            }
        }
    }

    #[test]
    fn the_conductor_model_is_a_tier_or_empty() {
        for good in ["", "small", "medium", "large", "max"] {
            assert!(
                value_from_text(SettingKey::ConductorModel, good).is_ok(),
                "{good}"
            );
        }
        assert!(value_from_text(SettingKey::ConductorModel, "opus").is_err());
    }

    #[test]
    fn the_conductor_effort_is_a_value_of_the_scale_or_empty() {
        for good in ["", "low", "medium", "high", "max"] {
            assert!(
                value_from_text(SettingKey::ConductorEffort, good).is_ok(),
                "{good}"
            );
        }
        assert!(value_from_text(SettingKey::ConductorEffort, "ultra").is_err());
    }
}
