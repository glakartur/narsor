//! Saving the server of `auth login --server` as `client.server`.
//!
//! After a sign-in with `--server`, the URL becomes the default server of
//! `narsor`, `narsor-cli` and `narsor-web`, when:
//!
//! - the server came from `--server` (never from `NARSOR_SERVER`, R13);
//! - the person owns the instance at the end of the command (R14);
//! - the configuration in force has no `client.server` yet (R8, R11).
//!
//! It goes to the file the cascade uses: a new user file when there is no
//! file at all (R9), the winning user or `--config` file otherwise (R10).
//! The system file is never written and never shadowed by a new user file
//! (R12): the cascade does not merge files.
//!
//! The edit is a text edit, so every comment and every other line of the
//! file stays as it was. The edited text must parse and give the URL back
//! before it is written. A save that cannot be done never fails the sign-in:
//! the person gets the lines to add by hand.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use crate::api::ServerOrigin;
use crate::config::cascade::{Candidate, CandidateKind};
use crate::config::{file, normalize_server_url, Scope, SettingKey};

use super::remote::ClaimStepOutcome;

/// The name of a configuration file `auth login` creates.
const CONFIG_FILE: &str = "config.yaml";

/// What `auth login` knows when it decides whether to save the server.
#[derive(Debug, Clone, Copy)]
pub struct SaveContext<'a> {
    /// Where the server of the sign-in came from.
    pub origin: ServerOrigin,
    /// How the ownership step ended.
    pub outcome: ClaimStepOutcome,
    /// The server of the sign-in.
    pub server: &'a str,
    /// The `client.server` in force; empty or `None` is unset.
    pub configured: Option<&'a str>,
    /// The configuration file the cascade uses, if any.
    pub winner: Option<&'a Candidate>,
    /// The user's configuration directory (`$XDG_CONFIG_HOME/narsor`).
    pub user_config_dir: Option<&'a Path>,
}

/// What to do with the server after a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveAction {
    /// Nothing to save and nothing to say.
    Nothing,
    /// Another server is saved; it stays.
    TellSavedIsOther(String),
    /// No configuration file exists: create this user file.
    CreateUserFile(PathBuf),
    /// Add the setting to this file.
    EditFile(PathBuf),
    /// The server cannot be saved automatically; the text says why and how.
    TellManual(String),
}

/// What to do with the server, from the facts of the sign-in alone.
pub fn decide(context: &SaveContext<'_>) -> SaveAction {
    if context.origin != ServerOrigin::Flag {
        return SaveAction::Nothing;
    }
    let Ok(server) = normalize_server_url(context.server) else {
        return SaveAction::Nothing;
    };
    if let Some(configured) = context.configured.filter(|value| !value.trim().is_empty()) {
        return if same_server(configured, &server) {
            SaveAction::Nothing
        } else {
            SaveAction::TellSavedIsOther(configured.to_string())
        };
    }
    if context.outcome != ClaimStepOutcome::Owner {
        return SaveAction::Nothing;
    }
    match context.winner {
        None => match context.user_config_dir {
            Some(dir) => SaveAction::CreateUserFile(dir.join(CONFIG_FILE)),
            None => SaveAction::TellManual(manual(
                &server,
                "cannot find your configuration directory (set HOME or XDG_CONFIG_HOME)",
                None,
            )),
        },
        Some(candidate) => match candidate.kind {
            CandidateKind::User | CandidateKind::Flag => {
                SaveAction::EditFile(candidate.path.clone())
            }
            CandidateKind::System => SaveAction::TellManual(manual(
                &server,
                &format!(
                    "the configuration in force is the system file {}",
                    candidate.path.display()
                ),
                Some(&candidate.path),
            )),
        },
    }
}

/// Decides, saves when it should, and tells the person what happened.
///
/// Only an error of `out` is returned: a save that fails is reported to
/// the person, and the sign-in stays a success.
pub fn save_server(context: &SaveContext<'_>, out: &mut dyn Write) -> io::Result<()> {
    let server = normalize_server_url(context.server).unwrap_or_default();
    match decide(context) {
        SaveAction::Nothing => Ok(()),
        SaveAction::TellSavedIsOther(saved) => writeln!(
            out,
            "The saved server is {saved} (client.server); it was not changed."
        ),
        SaveAction::TellManual(text) => writeln!(out, "{text}"),
        SaveAction::CreateUserFile(path) => {
            report(out, &server, &path, create_user_file(&path, &server))
        }
        SaveAction::EditFile(path) => report(out, &server, &path, edit_file(&path, &server)),
    }
}

fn report(
    out: &mut dyn Write,
    server: &str,
    path: &Path,
    result: Result<(), String>,
) -> io::Result<()> {
    match result {
        Ok(()) => writeln!(
            out,
            "Saved the server {server} in {} (client.server).",
            path.display()
        ),
        Err(reason) => writeln!(out, "{}", manual(server, &reason, Some(path))),
    }
}

/// The text that tells the person how to save the server by hand.
fn manual(server: &str, reason: &str, file: Option<&Path>) -> String {
    let place = match file {
        Some(path) => format!("to {}", path.display()),
        None => "to your configuration file".to_string(),
    };
    format!(
        "The server was not saved: {reason}. To save it, add these lines {place}:\n{}",
        section(server)
    )
    .trim_end()
    .to_string()
}

/// The `client` section with only the server, as it is written.
fn section(server: &str) -> String {
    format!("client:\n  server: {}\n", quoted(server))
}

fn quoted(server: &str) -> String {
    format!("\"{}\"", server.replace('\\', "\\\\").replace('"', "\\\""))
}

fn same_server(configured: &str, server: &str) -> bool {
    normalize_server_url(configured).is_ok_and(|configured| configured == server)
}

/// Adds `client.server` to the text of a configuration file, keeping every
/// other line as it is; an error says why the text cannot be edited.
///
/// The text must parse after the edit and give the server back, and the
/// edit must add no error the text did not already have.
pub fn edit_config_text(text: &str, server: &str) -> Result<String, String> {
    let edited = insert_server(text, server)?;
    let path = Path::new("config.yaml");
    let before = file::parse(path, text, &Scope::CLI);
    let after = file::parse(path, &edited, &Scope::CLI);
    let errors_before = before.errors.len();
    if after.errors.len() > errors_before {
        return Err("the file would not be valid after the change".to_string());
    }
    let saved = after
        .values
        .get(SettingKey::ClientServer)
        .and_then(|value| value.as_text());
    if saved != Some(server) {
        return Err("the file does not give the server back after the change".to_string());
    }
    Ok(edited)
}

/// The line edit of [`edit_config_text`], without the check.
fn insert_server(text: &str, server: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let headers: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| top_level_key(line) == Some("client"))
        .map(|(index, _)| index)
        .collect();
    let entry = format!("server: {}", quoted(server));
    match headers.as_slice() {
        [] => {
            let mut edited = text.to_string();
            if !edited.is_empty() && !edited.ends_with('\n') {
                edited.push('\n');
            }
            edited.push_str(&section(server));
            Ok(edited)
        }
        [header] => {
            let rest = lines[*header]
                .split_once(':')
                .map_or("", |(_, rest)| rest)
                .trim();
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err("its client section is not written as a block".to_string());
            }
            let block = block_lines(&lines, *header);
            let indent = block
                .clone()
                .map(|index| lines[index])
                .find(|line| !line.trim().is_empty())
                .map(|line| &line[..line.len() - line.trim_start().len()])
                .filter(|indent| !indent.is_empty())
                .unwrap_or("  ")
                .to_string();
            let mut edited: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
            let existing = block.clone().find(|index| {
                let line = lines[*index];
                line.starts_with(&indent) && line[indent.len()..].starts_with("server:")
            });
            match existing {
                Some(index) => {
                    let value = lines[index].trim()["server:".len()..].trim();
                    let value = value.split(" #").next().unwrap_or("").trim();
                    if !matches!(value, "" | "\"\"" | "''" | "~" | "null") {
                        return Err("its client.server already has a value".to_string());
                    }
                    let ending = if lines[index].ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    edited[index] = format!("{indent}{entry}{ending}");
                }
                None => {
                    if !edited[*header].ends_with('\n') {
                        edited[*header].push('\n');
                    }
                    edited.insert(header + 1, format!("{indent}{entry}\n"));
                }
            }
            Ok(edited.concat())
        }
        _ => Err("it has more than one client section".to_string()),
    }
}

/// The key of a top-level mapping line (`client:` gives `client`).
fn top_level_key(line: &str) -> Option<&str> {
    if line.starts_with([' ', '\t', '#', '-']) {
        return None;
    }
    // Only ASCII blanks: a key the YAML parser reads as another name (for
    // example with a no-break space) must not count as `client`.
    line.split_once(':')
        .map(|(key, _)| key.trim_end_matches([' ', '\t']))
}

/// The indexes of the lines below `header` that belong to its block: up to
/// the next line that starts at column 0 and is not a comment or blank.
fn block_lines(lines: &[&str], header: usize) -> std::ops::Range<usize> {
    let end = lines
        .iter()
        .enumerate()
        .skip(header + 1)
        .find(|(_, line)| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#') && !line.starts_with([' ', '\t'])
        })
        .map_or(lines.len(), |(index, _)| index);
    header + 1..end
}

/// Creates the user file with only the server. Its directory is created
/// `0700` when missing; an existing directory keeps its mode.
fn create_user_file(path: &Path, server: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    super::init::write_new_atomic(path, section(server).as_bytes(), 0o600)
        .map_err(|error| error.message)
}

/// Adds the server to an existing file, through a symbolic link to its
/// target, keeping the file's mode.
fn edit_file(path: &Path, server: &str) -> Result<(), String> {
    let target = fs::canonicalize(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let metadata = fs::metadata(&target)
        .map_err(|error| format!("cannot read {}: {error}", target.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", target.display()));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(format!("{} belongs to another user", target.display()));
    }
    let text = fs::read_to_string(&target)
        .map_err(|error| format!("cannot read {}: {error}", target.display()))?;
    let edited = edit_config_text(&text, server)?;
    let mode = metadata.permissions().mode() & 0o7777;
    super::init::replace_file(&target, edited.as_bytes(), mode).map_err(|error| error.message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://a.example.com";

    fn candidate(kind: CandidateKind, path: &str) -> Candidate {
        Candidate {
            kind,
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn the_server_is_saved_only_from_the_flag_by_an_owner_without_a_saved_server() {
        let user = candidate(CandidateKind::User, "/home/u/.config/narsor/config.yaml");
        let named = candidate(CandidateKind::Flag, "/tmp/narsor.yaml");
        let system = candidate(CandidateKind::System, "/etc/narsor/config.yaml");
        let dir = Path::new("/home/u/.config/narsor");
        let context = |origin, outcome, configured, winner| SaveContext {
            origin,
            outcome,
            server: "https://a.example.com/",
            configured,
            winner,
            user_config_dir: Some(dir),
        };
        use ClaimStepOutcome::{NotClaimed, NotOwner, Owner};
        use ServerOrigin::{Config, Env, Flag};
        let other = Some("https://b.example.com");
        let cases = [
            // AE1: no file at all.
            (
                context(Flag, Owner, None, None),
                SaveAction::CreateUserFile(dir.join("config.yaml")),
            ),
            // AE2: the user file.
            (
                context(Flag, Owner, None, Some(&user)),
                SaveAction::EditFile(user.path.clone()),
            ),
            (
                context(Flag, Owner, Some(""), Some(&user)),
                SaveAction::EditFile(user.path.clone()),
            ),
            (
                context(Flag, Owner, None, Some(&named)),
                SaveAction::EditFile(named.path.clone()),
            ),
            // AE3: another server is saved, whatever the claim gave.
            (
                context(Flag, Owner, other, Some(&user)),
                SaveAction::TellSavedIsOther("https://b.example.com".into()),
            ),
            (
                context(Flag, NotOwner, other, Some(&user)),
                SaveAction::TellSavedIsOther("https://b.example.com".into()),
            ),
            (
                context(Flag, Owner, Some("https://a.example.com"), Some(&user)),
                SaveAction::Nothing,
            ),
            // AE5: the variable, or the saved server itself.
            (context(Env, Owner, None, None), SaveAction::Nothing),
            (
                context(Config, Owner, Some(URL), Some(&user)),
                SaveAction::Nothing,
            ),
            // AE9, AE10: not the owner.
            (context(Flag, NotOwner, None, None), SaveAction::Nothing),
            (
                context(Flag, NotClaimed, None, Some(&user)),
                SaveAction::Nothing,
            ),
        ];
        for (context, expected) in cases {
            assert_eq!(decide(&context), expected, "{context:?}");
        }

        // AE4: the system file is in use; the user file would shadow it.
        let SaveAction::TellManual(text) = decide(&context(Flag, Owner, None, Some(&system)))
        else {
            panic!("the system file must not be written");
        };
        assert!(text.contains("/etc/narsor/config.yaml"), "{text}");
        assert!(text.contains("server: \"https://a.example.com\""), "{text}");
        assert!(!text.contains(".config/narsor"), "{text}");
    }

    #[test]
    fn the_edit_keeps_every_line_and_adds_only_the_server() {
        let with_tui = "# my settings\ntui:\n  refresh_interval: 5s # fast\n";
        let cases = [
            // AE2: no client section: appended, the rest is unchanged.
            (
                with_tui,
                format!("{with_tui}client:\n  server: \"{URL}\"\n"),
            ),
            // No final newline.
            (
                "tui:\n  refresh_interval: 5s",
                format!("tui:\n  refresh_interval: 5s\nclient:\n  server: \"{URL}\"\n"),
            ),
            // A section with only comments.
            (
                "client: # mine\n    # server: \"\"\ntui: {}\n",
                format!("client: # mine\n    server: \"{URL}\"\n    # server: \"\"\ntui: {{}}\n"),
            ),
            // An empty value is replaced, not doubled.
            (
                "client:\n  server: \"\"\n",
                format!("client:\n  server: \"{URL}\"\n"),
            ),
            // An empty file.
            ("", format!("client:\n  server: \"{URL}\"\n")),
        ];
        for (text, expected) in cases {
            assert_eq!(
                edit_config_text(text, URL).as_deref(),
                Ok(expected.as_str()),
                "{text}"
            );
        }
    }

    #[test]
    fn the_file_init_writes_gets_the_section_appended_below_its_comments() {
        let text =
            "global:\n  root: /x\n# client:\n#   # HTTPS URL of the server\n#   server: \"\"\n";
        let edited = edit_config_text(text, URL).unwrap();
        assert!(edited.starts_with(text));
        assert!(edited.ends_with(&format!("client:\n  server: \"{URL}\"\n")));
    }

    #[test]
    fn a_client_section_that_is_not_a_plain_block_is_not_edited() {
        for text in [
            "client: {}\n",
            "client:\n  server: https://b.example.com\n",
            "client:\n  server: \"\"\nclient:\n  server: \"\"\n",
        ] {
            assert!(edit_config_text(text, URL).is_err(), "{text}");
        }
    }

    #[test]
    fn a_key_that_only_looks_like_client_is_not_the_client_section() {
        // A no-break space makes another key; the edit must not panic on it.
        let text = "client\u{a0}:\n";
        let edited = edit_config_text(text, URL).unwrap();
        assert_eq!(edited, format!("{text}client:\n  server: \"{URL}\"\n"));
    }

    #[test]
    fn an_unrelated_broken_setting_does_not_stop_the_edit() {
        let text = "runner:\n  conductor:\n    model: enormous\n";
        assert!(edit_config_text(text, URL).is_ok());
    }

    #[test]
    fn an_edited_file_keeps_its_mode_and_its_symbolic_link() {
        let dir =
            std::env::temp_dir().join(format!("narsor-client-server-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.yaml");
        fs::write(&target, "tui:\n  refresh_interval: 5s\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let link = dir.join("config.yaml");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        edit_file(&link, URL).unwrap();

        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(fs::read_to_string(&target)
            .unwrap()
            .ends_with(&format!("server: \"{URL}\"\n")));
        fs::remove_dir_all(&dir).unwrap();
    }
}
