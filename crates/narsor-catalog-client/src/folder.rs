//! The owner's catalogue folder: what of it belongs to the catalogue, and
//! the only code that writes into it.
//!
//! The folder is the owner's. It can have a README, a `.git` folder or files
//! of an editor; [`collect`] leaves them out and names them. A link at a place
//! of the catalogue is refused, wherever it leads: a server or a component
//! would otherwise get a file from outside the folder (R26).
//!
//! [`apply`] writes files that come from a server. It accepts only paths of
//! the catalogue, writes through no link, and changes a file only while it
//! still has the content that the decision was made for.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use narsor_catalog::layout::{place_of, CatalogSource};
use narsor_catalog::validate::ValidationProblem;
use narsor_protocol::controller::MAX_CATALOGUE_BYTES;
use narsor_shared::catalog_paths::{
    AUTOMATIONS_DIR, CATALOG_SETS_FILE, COMPONENTS_DIR, OLD_RUNTIME_FILES, PROFILES_DIR,
    QUEUES_DIR, REPOSITORIES_DIR, RUNTIME_DIR, SETS_DIR, WORKFLOWS_DIR,
};

use crate::files::{FileEntry, Files};

/// The name of a file that [`apply`] is writing.
const TEMP_PREFIX: &str = ".narsor-";
const TEMP_SUFFIX: &str = ".tmp";

/// What the folder holds.
#[derive(Default)]
pub(crate) struct Collected {
    /// The files of the catalogue.
    pub files: Files,
    /// The entries that are not part of it, with the reason, by path. A
    /// folder is named once.
    pub left_out: Vec<(String, &'static str)>,
    /// Why entries of the catalogue cannot be used.
    pub problems: Vec<ValidationProblem>,
}

/// Whether the owner has a catalogue folder at `folder`.
pub(crate) fn exists(folder: &Path) -> bool {
    folder.is_dir()
}

/// Reads the folder. Nothing in it is changed.
pub(crate) fn collect(folder: &Path) -> io::Result<Collected> {
    let root = folder.canonicalize()?;
    let mut collected = Collected::default();
    let mut bytes = 0;
    let mut pending = vec![String::new()];
    while let Some(dir) = pending.pop() {
        let entries =
            fs::read_dir(root.join(&dir)).and_then(Iterator::collect::<Result<Vec<_>, _>>);
        let mut entries = match entries {
            Ok(entries) => entries,
            // Without the folder itself there is nothing to compare.
            Err(error) if dir.is_empty() => return Err(error),
            Err(error) => {
                collected.refuse(&dir, format!("it cannot be read: {error}"));
                continue;
            }
        };
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            let is_utf8 = name.to_str().is_some();
            let name = name.to_string_lossy();
            let path = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    collected.refuse(&path, format!("it cannot be read: {error}"));
                    continue;
                }
            };
            if let Some(reason) = left_out_reason(&path, &name, &metadata) {
                collected.left_out.push((path, reason));
            } else if !is_utf8 {
                collected.refuse(&path, "the name is not UTF-8");
            } else if metadata.is_dir() {
                pending.push(path);
            } else if !metadata.is_file() {
                collected.refuse(
                    &path,
                    "it is a symbolic link or a special file; the catalogue takes only files and \
                     folders that are inside your folder",
                );
            } else if bytes + metadata.len() > MAX_CATALOGUE_BYTES {
                collected.refuse(
                    &path,
                    format!(
                        "with this file the catalogue is larger than {} MiB",
                        MAX_CATALOGUE_BYTES / (1024 * 1024)
                    ),
                );
            } else {
                match read_no_follow(&entry.path()) {
                    Ok(content) => {
                        bytes += content.len() as u64;
                        let executable = is_executable(&metadata);
                        collected
                            .files
                            .insert(path, FileEntry::new(content, executable));
                    }
                    Err(error) => collected.refuse(&path, format!("it cannot be read: {error}")),
                }
            }
        }
    }
    collected.left_out.sort();
    collected.problems.sort();
    Ok(collected)
}

impl Collected {
    /// Whether the folder has nothing of a catalogue, also nothing that cannot
    /// be used.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.problems.is_empty()
    }

    fn refuse(&mut self, path: &str, reason: impl ToString) {
        self.problems.push(ValidationProblem::of_file(path, reason));
    }
}

/// Why the entry `path` is not part of the catalogue, if it is not.
fn left_out_reason(path: &str, name: &str, metadata: &fs::Metadata) -> Option<&'static str> {
    if path == SETS_DIR {
        return Some("the copies of catalog sets come from their git repositories");
    }
    if name.eq_ignore_ascii_case(".git") {
        return Some("it belongs to git");
    }
    if is_of_an_editor(name) {
        return Some("it is a temporary file");
    }
    // The files of a component go into a HOME as they are, also a README.
    if !is_in_component_files(path) {
        if name.ends_with(".example") {
            return Some("it is an example");
        }
        if matches!(name, "README.md" | ".gitignore" | ".gitattributes") {
            return Some("it is about the folder, not a part of the catalogue");
        }
    }
    let belongs = if metadata.is_file() {
        // The one definition of older versions: the check names the steps.
        place_of(path).is_ok() || is_old_runtime_file(path)
    } else if metadata.is_dir() {
        may_hold_items(path)
    } else {
        // A link stands for a file or for a folder.
        place_of(path).is_ok() || may_hold_items(path)
    };
    (!belongs).then_some("it is not a file of a catalogue")
}

fn is_old_runtime_file(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(dir, name)| dir == RUNTIME_DIR && OLD_RUNTIME_FILES.contains(&name))
}

/// Whether the folder `path` can have files of a catalogue below it.
fn may_hold_items(path: &str) -> bool {
    let is_top = [
        WORKFLOWS_DIR,
        QUEUES_DIR,
        REPOSITORIES_DIR,
        PROFILES_DIR,
        AUTOMATIONS_DIR,
        RUNTIME_DIR,
    ]
    .contains(&path);
    is_top || path == format!("{RUNTIME_DIR}/{COMPONENTS_DIR}") || {
        let is_inside_an_item = place_of(&format!("{path}/x")).is_ok();
        is_inside_an_item && CatalogSource::of(path) == CatalogSource::Own
    }
}

/// Whether `path` is in the `files/` folder of an own component.
fn is_in_component_files(path: &str) -> bool {
    matches!(
        path.split('/').collect::<Vec<_>>().as_slice(),
        [RUNTIME_DIR, COMPONENTS_DIR, _, "files", _, ..]
    )
}

pub(crate) fn is_of_an_editor(name: &str) -> bool {
    name.ends_with('~')
        || [".swp", ".swo", ".swx"]
            .iter()
            .any(|end| name.ends_with(end))
        || (name.starts_with('#') && name.ends_with('#'))
        || name.starts_with(".#")
        || name == ".DS_Store"
        || (name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX))
}

fn read_no_follow(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(bytes)
}

fn is_executable(metadata: &fs::Metadata) -> bool {
    metadata.permissions().mode() & 0o100 != 0
}

/// The file `path` of the folder as it is now; `None`: there is no file. It
/// is the `before` of a [`Change`] of that file.
pub(crate) fn read_file(folder: &Path, path: &str) -> io::Result<Option<FileEntry>> {
    let target = folder.join(path);
    match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() => Ok(Some(FileEntry::new(
            read_no_follow(&target)?,
            is_executable(&metadata),
        ))),
        Ok(_) => Err(io::Error::other(format!(
            "{path} is a symbolic link or not a file"
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// One change of the folder.
pub(crate) struct Change {
    pub path: String,
    /// What the folder has now; `None`: no file.
    pub before: Option<FileEntry>,
    /// What it gets; `None`: the file goes away.
    pub after: Option<FileEntry>,
}

/// Makes every change, or none when one of them is refused: then the error
/// has each refused path with the reason. A folder that does not exist is
/// made.
///
/// Each file is replaced atomically. After an error of the disk some changes
/// can be made already; the same call again completes them.
pub(crate) fn apply(folder: &Path, changes: &[Change]) -> Result<(), Vec<(String, String)>> {
    let named = |error: io::Error| vec![(folder.display().to_string(), error.to_string())];
    fs::create_dir_all(folder).map_err(named)?;
    // A link to the folder itself is the owner's own choice.
    let root = folder.canonicalize().map_err(named)?;
    let refused: Vec<(String, String)> = changes
        .iter()
        .filter_map(|change| {
            let problem = check(&root, change).err()?;
            Some((change.path.clone(), problem))
        })
        .collect();
    if !refused.is_empty() {
        return Err(refused);
    }
    for change in changes {
        // Again: the check of the others took time.
        check(&root, change)
            .and_then(|state| match state {
                Current::IsDone => Ok(()),
                Current::IsBefore => make(&root, change).map_err(|error| error.to_string()),
            })
            .map_err(|problem| vec![(change.path.clone(), problem)])?;
    }
    Ok(())
}

/// What the folder has at the path of a change.
enum Current {
    IsBefore,
    IsDone,
}

/// Whether `change` can be made now.
fn check(root: &Path, change: &Change) -> Result<Current, String> {
    let place = place_of(&change.path)?;
    if place.source != CatalogSource::Own {
        return Err("the files of a catalog set are not kept in your folder".to_string());
    }
    let mut dir = root.to_path_buf();
    let mut parts: Vec<&str> = change.path.split('/').collect();
    parts.pop();
    for part in parts {
        dir.push(part);
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "'{part}' in this path is a symbolic link or not a folder"
                ))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    let target = root.join(&change.path);
    let found = match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() => {
            let content = read_no_follow(&target).map_err(|error| error.to_string())?;
            Some(FileEntry::new(content, is_executable(&metadata)))
        }
        Ok(_) => return Err("it is a symbolic link or not a file".to_string()),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    if found == change.after {
        Ok(Current::IsDone)
    } else if found == change.before {
        Ok(Current::IsBefore)
    } else {
        Err("your folder has other content here, which is not overwritten".to_string())
    }
}

fn make(root: &Path, change: &Change) -> io::Result<()> {
    let target = root.join(&change.path);
    let Some(after) = &change.after else {
        fs::remove_file(&target)?;
        remove_empty_parents(root, &change.path);
        return Ok(());
    };
    let parent = target.parent().unwrap_or(root);
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        "{TEMP_PREFIX}{}{TEMP_SUFFIX}",
        uuid::Uuid::new_v4().simple()
    ));
    let written = write_new(&temp, after).and_then(|()| match &change.before {
        // `link` fails when a file came in the meantime; `rename` would
        // replace it.
        None => fs::hard_link(&temp, &target),
        Some(_) => fs::rename(&temp, &target),
    });
    let _ = fs::remove_file(&temp);
    written
}

fn write_new(path: &Path, file: &FileEntry) -> io::Result<()> {
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if file.executable { 0o755 } else { 0o644 })
        .open(path)?;
    out.write_all(&file.bytes.0)?;
    out.sync_all()
}

/// Removes the folders that the removed file `path` leaves empty, but not the
/// folder of a kind (`workflows/`).
fn remove_empty_parents(root: &Path, path: &str) {
    let mut parent: Option<&Path> = Path::new(path).parent();
    while let Some(dir) = parent.filter(|dir| dir.components().count() > 1) {
        // Fails for a folder that still has a file.
        if fs::remove_dir(root.join(dir)).is_err() {
            return;
        }
        parent = dir.parent();
    }
}

/// The path of the folder that names it in the state of an instance.
pub(crate) fn canonical(folder: &Path) -> PathBuf {
    folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf())
}

/// The registration file, whose entries belong to the sources of their sets.
pub(crate) const REGISTRATIONS: &str = CATALOG_SETS_FILE;
