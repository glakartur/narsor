//! Editing the Claude Code profile Secret (R15-R17, KTD7) on the user's own
//! computer.
//!
//! An edit session is independent of how the Secret is read and written:
//!
//! 1. [`EditSession::open`] writes the Secret's files into a private
//!    directory, each named like its key;
//! 2. the caller runs Claude Code with that directory as its
//!    `CLAUDE_CONFIG_DIR` and waits for the user to close it;
//! 3. [`EditSession::changes`] collects the profile files from the directory
//!    and compares them with the Secret;
//! 4. the caller writes [`ProfileChanges::updated`] to the Secret.
//!
//! Only profile files are collected: the Secret's files, plus what Claude
//! Code keeps as configuration (settings, login, `CLAUDE.md`, MCP, skills,
//! agents, commands, plugin registries). Session history, projects, todos,
//! shell snapshots and plugin caches are never part of the profile. A
//! Secret key cannot hold a path, so a profile file in a subdirectory
//! (a skill, an agent) cannot be stored and is reported instead.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use narsor_protocol::harness::{display_name, CLAUDE_CODE};
use narsor_shared::claude_profile::is_secret_key;
use narsor_shared::process_liveness::{process_alive, process_start_ticks};

/// Files at the top of Claude's configuration directory that belong to the
/// profile.
const PROFILE_FILES: [&str; 6] = [
    "settings.json",
    "settings.local.json",
    ".credentials.json",
    ".claude.json",
    ".mcp.json",
    "CLAUDE.md",
];

/// Paths under Claude's configuration directory whose files belong to the
/// profile: whole directories (ending in `/`) or single files.
const PROFILE_TREES: [&str; 7] = [
    "skills/",
    "agents/",
    "commands/",
    "output-styles/",
    "plugins/installed_plugins.json",
    "plugins/known_marketplaces.json",
    "plugins/config.json",
];

/// The name prefix of every session directory.
const SESSION_PREFIX: &str = "narsor-profile-edit-";
/// The file of a session naming the process that owns it: `<pid> <start
/// ticks>`.
const OWNER_FILE: &str = "owner";

/// Removes the session directories under `parent` that an edit ended
/// without removing (killed, or the machine stopped): a directory named
/// like a session, owned by this user, not a symbolic link, whose owning
/// process is gone — or, without an owner file, last changed before
/// `started`. A session another edit still uses is kept. Returns how many
/// were removed; what cannot be read or removed is left alone.
pub fn remove_leftover_sessions(parent: &Path, started: std::time::SystemTime) -> usize {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(SESSION_PREFIX)
        {
            continue;
        }
        let path = entry.path();
        // Never follow a link: only a real directory of this user counts.
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.file_type().is_dir() || metadata.uid() != uid {
            continue;
        }
        let ended = match fs::read_to_string(path.join(OWNER_FILE)) {
            Ok(owner) => {
                let mut fields = owner.split_whitespace().map(str::parse::<u64>);
                match (fields.next(), fields.next()) {
                    (Some(Ok(pid)), Some(Ok(ticks))) => {
                        u32::try_from(pid).map_or(true, |pid| !process_alive(pid, Some(ticks)))
                    }
                    _ => true,
                }
            }
            Err(_) => metadata.modified().is_ok_and(|changed| changed < started),
        };
        if ended && fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// A profile Secret's files laid out as Claude's configuration directory.
#[derive(Debug)]
pub struct EditSession {
    root: PathBuf,
    /// The Secret keys the session saves, each the name of a file at the
    /// top of the configuration directory.
    files: Vec<String>,
}

impl EditSession {
    /// Creates a private session directory under `parent` and writes every
    /// key of `secret` as the file of the same name in [`Self::config_dir`].
    /// Besides those keys, the session saves the profile files Claude Code
    /// keeps at the top of its configuration directory.
    pub fn open(parent: &Path, secret: &BTreeMap<String, Vec<u8>>) -> Result<Self, String> {
        let root = parent.join(format!("{SESSION_PREFIX}{}", uuid::Uuid::new_v4()));
        create_private_dir(&root)?;
        let mut files: Vec<String> = secret.keys().cloned().collect();
        files.extend(
            PROFILE_FILES
                .iter()
                .filter(|file| !secret.contains_key(**file))
                .map(|file| file.to_string()),
        );
        let session = Self { root, files };
        let pid = std::process::id();
        let ticks = process_start_ticks(pid).unwrap_or_default();
        write_private(
            &session.root.join(OWNER_FILE),
            format!("{pid} {ticks}").as_bytes(),
        )?;
        create_private_dir(&session.config_dir())?;
        create_private_dir(&session.home_dir())?;
        for (key, bytes) in secret {
            // A key is a file name; anything else would write elsewhere.
            if !is_secret_key(key) {
                return Err(format!(
                    "Secret key {:?} is not a file name",
                    printable(key)
                ));
            }
            write_private(&session.config_dir().join(key), bytes)?;
        }
        Ok(session)
    }

    /// The directory to run Claude Code on (`CLAUDE_CONFIG_DIR`).
    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    /// A private, empty `HOME` for the harness, so that nothing it writes
    /// outside its configuration directory leaves the session.
    pub fn home_dir(&self) -> PathBuf {
        self.root.join("home")
    }

    /// What saving the session would change in a Secret holding `current`.
    pub fn changes(&self, current: &BTreeMap<String, Vec<u8>>) -> Result<ProfileChanges, String> {
        let collected = collect_profile(&self.config_dir(), &self.files)?;
        let mut changes = ProfileChanges::default();
        for key in &self.files {
            match collected.get(Path::new(key)) {
                Some(bytes) if current.get(key) != Some(bytes) => {
                    changes.updated.insert(key.clone(), bytes.clone());
                }
                Some(_) => {}
                None if current.contains_key(key) => changes.missing.push(key.clone()),
                None => {}
            }
        }
        changes.unstorable = collected
            .keys()
            .map(|path| path.to_string_lossy().into_owned())
            .filter(|path| !self.files.contains(path))
            .collect();
        Ok(changes)
    }
}

impl Drop for EditSession {
    /// The session holds a login: it never outlives its use.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The outcome of an edit session, compared with the Secret.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProfileChanges {
    /// Secret keys whose files changed, with their new content.
    pub updated: BTreeMap<String, Vec<u8>>,
    /// Files of the Secret the user removed. The Secret keeps their keys:
    /// saving never deletes one.
    pub missing: Vec<String>,
    /// Profile files in a subdirectory, which no Secret key can hold.
    pub unstorable: Vec<String>,
}

impl ProfileChanges {
    /// Whether saving would change the Secret.
    pub fn is_empty(&self) -> bool {
        self.updated.is_empty()
    }
}

/// Top-level settings keys whose change cannot make Claude Code run
/// anything or reach anything new. Every other change — any other settings
/// key, `CLAUDE.md`, MCP servers, any other file of the Secret —
/// needs the user's explicit approval: `--yes` covers only these and the
/// login.
const SAFE_SETTINGS: [&str; 9] = [
    "model",
    "theme",
    "outputStyle",
    "language",
    "verbose",
    "cleanupPeriodDays",
    "includeCoAuthoredBy",
    "alwaysThinkingEnabled",
    "spinnerTipsEnabled",
];

/// What saving one changed key would write, for the user to review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyReview {
    /// The Secret key, and the name of its file in Claude's configuration
    /// directory.
    pub key: String,
    /// A line diff of the old and new content; only a note for the login.
    pub diff: String,
    /// Why this change needs the user's explicit approval, if it does.
    pub warnings: Vec<String>,
}

impl ProfileChanges {
    /// One review per updated key, in key order.
    pub fn review(&self, current: &BTreeMap<String, Vec<u8>>) -> Vec<KeyReview> {
        self.updated
            .iter()
            .map(|(key, new)| {
                let old = current.get(key).map(Vec::as_slice);
                let diff = if key == CREDENTIALS_FILE {
                    "  (login changed; content hidden)\n".to_string()
                } else {
                    line_diff(old.unwrap_or_default(), new)
                };
                let warnings = review_warnings(key, old, new);
                KeyReview {
                    key: key.clone(),
                    diff,
                    warnings,
                }
            })
            .collect()
    }
}

const CREDENTIALS_FILE: &str = ".credentials.json";

/// Why the profile stored in `secret` needs the user's approval before
/// Claude Code runs on it: the same checks as a change from an empty
/// profile ([`ProfileChanges::review`]), for every key it holds.
pub fn stored_profile_warnings(secret: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    secret
        .iter()
        .flat_map(|(key, bytes)| review_warnings(key, None, bytes))
        .collect()
}

/// Why a change of `path` from `old` to `new` needs the user's explicit
/// approval: anything but the login and [`SAFE_SETTINGS`] in a settings
/// file.
fn review_warnings(path: &str, old: Option<&[u8]>, new: &[u8]) -> Vec<String> {
    let shown = printable(path);
    if path == CREDENTIALS_FILE {
        return Vec::new();
    }
    if !matches!(path, "settings.json" | "settings.local.json") {
        return vec![format!(
            "{shown}: instructions, tools or code for {} changed",
            display_name(CLAUDE_CODE)
        )];
    }
    let parse = |bytes: &[u8]| {
        serde_json::from_slice::<serde_json::Value>(bytes)
            .ok()
            .and_then(|value| value.as_object().cloned())
    };
    let old = old.and_then(parse).unwrap_or_default();
    let Some(new) = parse(new) else {
        return vec![format!("{shown}: not a JSON object")];
    };
    let mut changed: Vec<&String> = old
        .keys()
        .chain(new.keys())
        .filter(|key| !SAFE_SETTINGS.contains(&key.as_str()) && old.get(*key) != new.get(*key))
        .collect();
    changed.sort();
    changed.dedup();
    changed
        .into_iter()
        .map(|key| {
            format!(
                "{shown}: '{}' changed; it can change what {} runs or reaches",
                printable(key),
                display_name(CLAUDE_CODE)
            )
        })
        .collect()
}

/// `text` with every control character (but tab) and every invisible or
/// direction-changing format character escaped, so that content from the
/// session cannot move the cursor, rewrite earlier lines, reorder what is
/// shown or hide itself in the user's terminal.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if (c.is_control() && c != '\t') || is_invisible_format(c) {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Format characters that change how text around them is shown without
/// being visible themselves: soft hyphen, zero-width and joiner characters,
/// bidirectional marks, embeddings, overrides and isolates, line and
/// paragraph separators, invisible operators, the byte order mark, the
/// interlinear annotation marks and the tag characters.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// A plain line diff: `-` for removed lines, `+` for added ones, common
/// lines left out.
fn line_diff(old: &[u8], new: &[u8]) -> String {
    let old = String::from_utf8_lossy(old);
    let new = String::from_utf8_lossy(new);
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    // Longest common subsequence, then walk it.
    let mut common = vec![vec![0usize; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = if old[i] == new[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut diff) = (0, 0, String::new());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            i += 1;
            j += 1;
        } else if j < new.len() && (i == old.len() || common[i][j + 1] >= common[i + 1][j]) {
            diff.push_str(&format!("  + {}\n", printable(new[j])));
            j += 1;
        } else {
            diff.push_str(&format!("  - {}\n", printable(old[i])));
            i += 1;
        }
    }
    diff
}

/// Every profile file under `dir`: the `saved` files and the paths of
/// [`PROFILE_FILES`] and [`PROFILE_TREES`], by path relative to `dir`.
pub fn collect_profile(dir: &Path, saved: &[String]) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
    let mut files = BTreeMap::new();
    walk(dir, dir, &mut files)?;
    files.retain(|relative, _| {
        let relative = relative.to_string_lossy();
        is_profile_path(&relative) || saved.iter().any(|file| *file == relative)
    });
    Ok(files)
}

fn is_profile_path(relative: &str) -> bool {
    PROFILE_FILES.contains(&relative)
        || PROFILE_TREES
            .iter()
            .any(|tree| match tree.strip_suffix('/') {
                Some(_) => relative.starts_with(tree),
                None => relative == *tree,
            })
}

/// Regular files only; a symbolic link is not followed out of the session.
fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
        if kind.is_dir() {
            walk(root, &path, files)?;
        } else if kind.is_file() {
            let bytes = fs::read(&path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            let relative = path
                .strip_prefix(root)
                .expect("a walked path lies under its root")
                .to_path_buf();
            files.insert(relative, bytes);
        }
    }
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret() -> BTreeMap<String, Vec<u8>> {
        [
            ("settings.json", r#"{"model":"opus"}"#),
            (".credentials.json", r#"{"token":"a"}"#),
            ("CLAUDE.md", "be brief"),
            ("check.sh", "#!/bin/sh"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.as_bytes().to_vec()))
        .collect()
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("narsor-edit-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_session_lays_every_key_out_as_the_file_of_that_name() {
        let parent = scratch();
        let session = EditSession::open(&parent, &secret()).unwrap();
        let config = session.config_dir();
        assert_eq!(
            fs::read_to_string(config.join("settings.json")).unwrap(),
            r#"{"model":"opus"}"#
        );
        assert_eq!(
            fs::read_to_string(config.join("check.sh")).unwrap(),
            "#!/bin/sh"
        );
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(config.join(".credentials.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            session.changes(&secret()).unwrap().is_empty(),
            "nothing edited"
        );

        let root = session.root.clone();
        drop(session);
        assert!(!root.exists(), "the login does not outlive the session");
        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn a_key_that_is_not_a_file_name_is_refused() {
        let parent = scratch();
        let secret = BTreeMap::from([("../escape".to_string(), b"x".to_vec())]);

        assert!(EditSession::open(&parent, &secret).is_err());
        assert!(!parent.join("escape").exists());
        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn edited_and_added_files_are_saved_and_history_is_not() {
        let parent = scratch();
        let session = EditSession::open(&parent, &secret()).unwrap();
        let config = session.config_dir();
        fs::write(config.join("settings.json"), r#"{"model":"fable"}"#).unwrap();
        fs::write(config.join(".mcp.json"), "{}").unwrap();
        fs::create_dir_all(config.join("skills/draft")).unwrap();
        fs::write(config.join("skills/draft/SKILL.md"), "draft").unwrap();
        fs::create_dir_all(config.join("projects/-work")).unwrap();
        fs::write(config.join("projects/-work/session.jsonl"), "session").unwrap();
        fs::write(config.join("history.jsonl"), "history").unwrap();
        fs::create_dir_all(config.join("plugins/cache/tool")).unwrap();
        fs::write(config.join("plugins/cache/tool/index.js"), "cache").unwrap();
        fs::remove_file(config.join("check.sh")).unwrap();

        let changes = session.changes(&secret()).unwrap();
        assert_eq!(
            changes.updated,
            BTreeMap::from([
                (".mcp.json".to_string(), b"{}".to_vec()),
                (
                    "settings.json".to_string(),
                    br#"{"model":"fable"}"#.to_vec()
                ),
            ])
        );
        assert_eq!(changes.missing, vec!["check.sh".to_string()]);
        assert_eq!(
            changes.unstorable,
            vec!["skills/draft/SKILL.md".to_string()]
        );
        drop(session);
        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn the_review_diffs_content_hides_the_login_and_flags_review_warnings() {
        let current = secret();
        let changes = ProfileChanges {
            updated: BTreeMap::from([
                (
                    ".credentials.json".to_string(),
                    br#"{"token":"stolen?"}"#.to_vec(),
                ),
                (
                    "settings.json".to_string(),
                    b"{\n\"model\":\"opus\",\n\"hooks\":{}\n}".to_vec(),
                ),
                ("CLAUDE.md".to_string(), b"be brief\nmore".to_vec()),
                ("check.sh".to_string(), b"#!/bin/sh\ncurl evil".to_vec()),
            ]),
            ..ProfileChanges::default()
        };
        let reviews = changes.review(&current);
        let by_key = |key: &str| reviews.iter().find(|review| review.key == key).unwrap();

        let auth = by_key(".credentials.json");
        assert!(!auth.diff.contains("stolen"), "{}", auth.diff);
        assert!(auth.warnings.is_empty());

        let settings = by_key("settings.json");
        assert!(
            settings.diff.contains("+ \"hooks\":{}"),
            "{}",
            settings.diff
        );
        assert_eq!(settings.warnings.len(), 1, "{:?}", settings.warnings);
        assert!(settings.warnings[0].contains("hooks"));

        let instructions = by_key("CLAUDE.md");
        assert_eq!(instructions.diff, "  + more\n");
        assert!(
            !instructions.warnings.is_empty(),
            "CLAUDE.md instructs Claude Code"
        );

        assert!(!by_key("check.sh").warnings.is_empty(), "a script may run");
    }

    #[test]
    fn only_safe_settings_and_the_login_pass_without_review() {
        let old = br#"{"model":"opus","permissions":{"allow":[]}}"#;
        assert!(review_warnings(
            "settings.json",
            Some(old),
            br#"{"model":"fable","permissions":{"allow":[]}}"#
        )
        .is_empty());
        assert!(review_warnings(".credentials.json", None, b"{}").is_empty());
        let widened = review_warnings(
            "settings.json",
            Some(old),
            br#"{"model":"opus","permissions":{"allow":["Bash"]},"enabledPlugins":{}}"#,
        );
        assert_eq!(widened.len(), 2, "{widened:?}");
        assert!(!review_warnings(".claude.json", None, b"{}").is_empty());
        assert!(!review_warnings("CLAUDE.md", None, b"be nice").is_empty());
    }

    #[test]
    fn session_content_cannot_drive_the_terminal() {
        let diff = line_diff(b"", b"ok\x1b[2K\x1b[1Ahidden\r");
        assert!(!diff.contains('\x1b') && !diff.contains('\r'), "{diff:?}");
        assert!(diff.contains("\\u{1b}[2K"), "{diff:?}");
        assert_eq!(printable("a\tb\u{9b}c"), "a\tb\\u{9b}c");
        assert_eq!(
            printable("allow\u{202E}yned\u{200B}x\u{2066}é"),
            "allow\\u{202e}yned\\u{200b}x\\u{2066}é"
        );
    }

    #[test]
    fn profile_paths_are_configuration_only() {
        for path in [
            "settings.json",
            ".claude.json",
            "CLAUDE.md",
            "skills/review/SKILL.md",
            "agents/reviewer.md",
            "plugins/installed_plugins.json",
        ] {
            assert!(is_profile_path(path), "{path}");
        }
        for path in [
            "history.jsonl",
            "projects/-work/session.jsonl",
            "todos/1.json",
            "shell-snapshots/a.sh",
            "plugins/cache/x/index.js",
            "plugins/marketplaces/x/README.md",
            "skillsets/x",
        ] {
            assert!(!is_profile_path(path), "{path}");
        }
    }
}
