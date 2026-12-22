//! Files copied into a private HOME: the runner's before a task starts, the
//! automation worker's before each claim, and the copy of the host files the
//! controller keeps for that worker.
//!
//! A *home source* is a file or a directory with a target relative to HOME.
//! Its target is overwritten from the source: a file is replaced, a
//! directory is replaced as a whole, so a file removed from the source is
//! gone from HOME too. Every written file and directory belongs to its owner
//! only. Nothing is written through a symbolic link at a target or at a
//! temporary file; what may be on the way to a target is the caller's choice
//! ([`link_on_the_way`], [`clear_target`]).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

/// Prefix of the entries a Secret volume keeps for itself (`..data`,
/// `..2026_10_18_…`): its machinery, not part of a source.
const VOLUME_INTERNAL_PREFIX: &str = "..";

/// A file operation that failed, with its path. Holds no content.
#[derive(Debug, thiserror::Error)]
#[error("{path}: {source}", path = .path.display())]
pub struct FileError {
    /// Where.
    pub path: PathBuf,
    /// What the OS said.
    #[source]
    pub source: io::Error,
}

impl FileError {
    fn at(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self {
            path: path.to_path_buf(),
            source,
        }
    }
}

type Result<T> = std::result::Result<T, FileError>;

/// One read-only source and where it goes under the private HOME.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeSource {
    /// The read-only file or directory.
    pub source: PathBuf,
    /// The target, relative to the private HOME.
    pub target: PathBuf,
}

impl FromStr for HomeSource {
    type Err = String;

    /// Parses `<source>=<target>`. The target is after the last `=`, so a
    /// source path may itself hold one.
    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let Some((source, target)) = value.rsplit_once('=') else {
            return Err(format!(
                "'{value}' is not <source>=<target relative to HOME>"
            ));
        };
        if source.is_empty() {
            return Err(format!("'{value}' names no source"));
        }
        let target = PathBuf::from(target);
        check_target(&target)?;
        Ok(Self {
            source: source.into(),
            target,
        })
    }
}

/// A target is a non-empty relative path made of plain names: no root, no
/// `..`, so it cannot leave HOME by its spelling.
pub fn check_target(target: &Path) -> std::result::Result<(), String> {
    let plain = target
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if target.as_os_str().is_empty() || !plain {
        return Err(format!(
            "the home source target '{}' must be a relative path inside HOME, without '..'",
            target.display()
        ));
    }
    Ok(())
}

/// The directories between `home` and `target`, the outermost first.
fn ancestors(home: &Path, target: &Path) -> Vec<PathBuf> {
    let mut path = home.to_path_buf();
    target
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .map(|component| {
            path.push(component);
            path.clone()
        })
        .collect()
}

/// The symbolic link a write to `target` below `home` would pass through.
pub fn link_on_the_way(home: &Path, target: &Path) -> Option<PathBuf> {
    ancestors(home, target).into_iter().find(|path| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    })
}

/// Makes the way to `target` below `home` free for a write: whatever is on
/// it and is not a directory (a link, a file) is removed, and a directory
/// closed to its owner is opened again.
pub fn clear_target(home: &Path, target: &Path) -> Result<()> {
    open_to_owner(home);
    for path in ancestors(home, target) {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => open_to_owner(&path),
            Ok(_) => fs::remove_file(&path).map_err(FileError::at(&path))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(FileError::at(&path)(error)),
        }
    }
    Ok(())
}

/// Gives the owner of the directory `path` full access to it. A failure
/// shows at the write that needs the access.
fn open_to_owner(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.is_dir() && metadata.mode() & 0o700 != 0o700 {
            let mode = (metadata.mode() & 0o777) | 0o700;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        }
    }
}

/// Replaces `target` with the current content of `source`, a file or a
/// directory.
pub fn copy_home_source(source: &Path, target: &Path) -> Result<()> {
    let metadata = fs::metadata(source).map_err(FileError::at(source))?;
    if metadata.is_dir() {
        let files = read_tree(source)?;
        if let Some(parent) = target.parent() {
            create_private_dir(parent)?;
        }
        replace_tree(target, &files)
    } else {
        let bytes = fs::read(source).map_err(FileError::at(source))?;
        write_private(target, &bytes, metadata.mode() & 0o111 != 0)
    }
}

/// Makes `copy` the current content of the host path `source`; an equal copy
/// is left alone. A symbolic link inside a source directory that leaves the
/// directory is an error: in a container that mounts the directory it leads
/// nowhere, and here it could reach any file of the host.
pub fn mirror_home_source(source: &Path, copy: &Path) -> Result<()> {
    let root = fs::canonicalize(source).map_err(FileError::at(source))?;
    let metadata = fs::metadata(&root).map_err(FileError::at(source))?;
    if metadata.is_dir() {
        let files = read_files(&root, true)?;
        if copy.is_dir() && read_tree(copy).is_ok_and(|current| current == files) {
            return Ok(());
        }
        return replace_tree(copy, &files);
    }
    if !metadata.is_file() {
        return Err(FileError::at(source)(io::Error::other(
            "not a file or a directory",
        )));
    }
    let bytes = fs::read(&root).map_err(FileError::at(source))?;
    let executable = metadata.mode() & 0o111 != 0;
    let current = fs::metadata(copy)
        .is_ok_and(|current| current.is_file() && (current.mode() & 0o111 != 0) == executable);
    if current && fs::read(copy).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    write_private(copy, &bytes, executable)
}

/// Makes the files of `copy` (0700, each file 0600) those of the secrets
/// directory `source`: changed ones are replaced whole, and one that is gone
/// or cannot be read any more is removed, so a secret the owner took away
/// never stays. A `source` that does not exist has no files. Hidden entries
/// are no secrets: an editor's file, the versions of a mounted Secret.
///
/// Returns the secrets that cannot be read, each with the reason.
pub fn mirror_secrets(source: &Path, copy: &Path) -> Result<Vec<(String, io::Error)>> {
    create_private_dir(copy)?;
    fs::set_permissions(copy, fs::Permissions::from_mode(0o700)).map_err(FileError::at(copy))?;
    let entries = match fs::read_dir(source).and_then(Iterator::collect::<io::Result<Vec<_>>>) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(FileError::at(source)(error)),
    };
    let mut kept = Vec::new();
    let mut unreadable = Vec::new();
    for entry in entries {
        let Some(name) = entry
            .file_name()
            .to_str()
            .filter(|name| !name.starts_with('.'))
            .map(str::to_string)
        else {
            continue;
        };
        if !fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_file()) {
            continue;
        }
        let value = match fs::read(entry.path()) {
            Ok(value) => value,
            Err(error) => {
                unreadable.push((name, error));
                continue;
            }
        };
        let target = copy.join(&name);
        if fs::read(&target).ok().as_ref() != Some(&value) {
            write_private(&target, &value, false)?;
        }
        kept.push(name);
    }
    for entry in fs::read_dir(copy).map_err(FileError::at(copy))? {
        let entry = entry.map_err(FileError::at(copy))?;
        let name = entry.file_name();
        if !kept.iter().any(|kept| name == kept.as_str()) {
            remove_any(&entry.path())?;
        }
    }
    Ok(unreadable)
}

/// One file of a tree.
#[derive(PartialEq, Eq)]
pub struct TreeFile {
    /// Its content.
    pub bytes: Vec<u8>,
    /// Whether anyone may execute it.
    pub executable: bool,
}

/// Every regular file under `root`, by its path relative to `root`,
/// following symbolic links (a Secret volume is made of them) and skipping
/// the volume's own entries.
pub fn read_tree(root: &Path) -> Result<BTreeMap<PathBuf, TreeFile>> {
    read_files(root, false)
}

/// [`read_tree`]; with `confined`, a link that leads out of the canonical
/// directory `root`, or back to a directory that holds it, is an error.
fn read_files(root: &Path, confined: bool) -> Result<BTreeMap<PathBuf, TreeFile>> {
    /// `real` holds the canonical directories from `root` to `dir` of a
    /// confined walk.
    fn walk(
        root: &Path,
        dir: &Path,
        mut real: Option<&mut Vec<PathBuf>>,
        files: &mut BTreeMap<PathBuf, TreeFile>,
    ) -> Result<()> {
        for entry in fs::read_dir(dir).map_err(FileError::at(dir))? {
            let entry = entry.map_err(FileError::at(dir))?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(VOLUME_INTERNAL_PREFIX)
            {
                continue;
            }
            let path = entry.path();
            if let Some(dirs) = real.as_deref_mut() {
                let target = fs::canonicalize(&path).map_err(FileError::at(&path))?;
                if !target.starts_with(root) || dirs.contains(&target) {
                    return Err(FileError::at(&path)(io::Error::other(
                        "a symbolic link that leaves the copied directory or leads back up",
                    )));
                }
                dirs.push(target);
            }
            let metadata = fs::metadata(&path).map_err(FileError::at(&path))?;
            if metadata.is_dir() {
                walk(root, &path, real.as_deref_mut(), files)?;
            } else if metadata.is_file() {
                let bytes = fs::read(&path).map_err(FileError::at(&path))?;
                let relative = path
                    .strip_prefix(root)
                    .expect("a walked path lies under its root")
                    .to_path_buf();
                let executable = metadata.mode() & 0o111 != 0;
                files.insert(relative, TreeFile { bytes, executable });
            }
            if let Some(dirs) = real.as_deref_mut() {
                dirs.pop();
            }
        }
        Ok(())
    }

    let mut files = BTreeMap::new();
    let mut real = confined.then(|| vec![root.to_path_buf()]);
    walk(root, root, real.as_mut(), &mut files)?;
    Ok(files)
}

/// Writes the file `path` readable by its owner only — it may hold a login —
/// through a new sibling file, so a reader never sees half of it. Whatever
/// was at `path` is replaced; a link there is not followed.
pub fn write_private(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    let parent = path.parent().unwrap_or(path);
    create_private_dir(parent)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = parent.join(format!(".{name}.narsor-partial"));
    remove_any(&temporary)?;
    let mode = if executable { 0o700 } else { 0o600 };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .map_err(FileError::at(&temporary))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(FileError::at(&temporary))?;
    if fs::symlink_metadata(path).is_ok_and(|existing| existing.is_dir()) {
        remove_any(path)?;
    }
    fs::rename(&temporary, path).map_err(FileError::at(path))
}

/// Creates the directory `path` and its missing parents, each open to its
/// owner only.
pub fn create_private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(FileError::at(path))
}

/// Replaces `target` with a directory of exactly `files`: written aside,
/// then swapped in, so a crash leaves either the old tree or the new one.
pub fn replace_tree(target: &Path, files: &BTreeMap<PathBuf, TreeFile>) -> Result<()> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let partial = target.with_file_name(format!("{name}.partial"));
    remove_any(&partial)?;
    create_private_dir(&partial)?;
    for (relative, file) in files {
        write_private(&partial.join(relative), &file.bytes, file.executable)?;
    }
    remove_any(target)?;
    fs::rename(&partial, target).map_err(FileError::at(target))
}

/// Removes whatever is at `path`, if anything: a file, a link (not what it
/// points at) or a directory with all in it, also one whose directories are
/// closed to their owner.
pub fn remove_any(path: &Path) -> Result<()> {
    let is_dir = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_dir(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(FileError::at(path)(error)),
    };
    let removed = if is_dir {
        fs::remove_dir_all(path).or_else(|_| {
            open_tree(path);
            fs::remove_dir_all(path)
        })
    } else {
        fs::remove_file(path)
    };
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(FileError::at(path)(error)),
        _ => Ok(()),
    }
}

fn open_tree(dir: &Path) {
    open_to_owner(dir);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            open_tree(&entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let id: u64 = rand::random();
            let dir = std::env::temp_dir().join(format!("narsor-home-files-{id:x}"));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, relative: &str, content: &str) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            open_tree(&self.0);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What a program left at a target, on the way to it or at the
    /// temporary file never decides where a file is written.
    #[test]
    fn a_file_reaches_its_target_whatever_a_program_left_there() {
        type Leave = fn(&Path, &Path);
        let cases: [(&str, Leave); 6] = [
            ("a link at the target", |home, outside| {
                fs::create_dir(home.join(".config")).unwrap();
                symlink(outside, home.join(".config/token")).unwrap();
            }),
            ("a full directory at the target", |home, _| {
                fs::create_dir_all(home.join(".config/token/x")).unwrap();
            }),
            ("a link on the way", |home, outside| {
                symlink(outside.parent().unwrap(), home.join(".config")).unwrap();
            }),
            ("a file on the way", |home, _| {
                fs::write(home.join(".config"), "x").unwrap();
            }),
            ("a link at the temporary file", |home, outside| {
                fs::create_dir(home.join(".config")).unwrap();
                symlink(outside, home.join(".config/.token.narsor-partial")).unwrap();
            }),
            ("a closed directory", |home, _| {
                fs::create_dir(home.join(".config")).unwrap();
                fs::set_permissions(home.join(".config"), fs::Permissions::from_mode(0o000))
                    .unwrap();
            }),
        ];
        for (case, leave) in cases {
            let dir = Dir::new();
            let outside = dir.put("outside/token", "theirs");
            let home = dir.0.join("home");
            fs::create_dir(&home).unwrap();
            leave(&home, &outside);

            clear_target(&home, Path::new(".config/token")).expect(case);
            write_private(&home.join(".config/token"), b"ours", false).expect(case);

            let written = home.join(".config/token");
            let metadata = fs::symlink_metadata(&written).unwrap();
            assert!(metadata.is_file(), "{case}");
            assert_eq!(metadata.mode() & 0o777, 0o600, "{case}");
            assert_eq!(fs::read(&written).unwrap(), b"ours", "{case}");
            assert_eq!(fs::read_to_string(&outside).unwrap(), "theirs", "{case}");
        }
    }

    #[test]
    fn the_copy_of_a_host_directory_follows_it_but_takes_nothing_from_outside() {
        let dir = Dir::new();
        dir.put("source/config.yml", "one");
        dir.put("source/old", "old");
        symlink("config.yml", dir.0.join("source/alias")).unwrap();
        let (source, copy) = (dir.0.join("source"), dir.0.join("copy"));
        mirror_home_source(&source, &copy).unwrap();
        assert_eq!(fs::read_to_string(copy.join("alias")).unwrap(), "one");

        fs::remove_file(source.join("old")).unwrap();
        // An editor replaces the file instead of writing into it.
        fs::rename(dir.put("new", "two"), source.join("config.yml")).unwrap();
        mirror_home_source(&source, &copy).unwrap();
        assert_eq!(fs::read_to_string(copy.join("config.yml")).unwrap(), "two");
        assert!(!copy.join("old").exists());

        let secret = dir.put("secret", "theirs");
        for link in [secret.as_path(), Path::new("."), Path::new("..")] {
            symlink(link, source.join("link")).unwrap();
            let error = mirror_home_source(&source, &copy).unwrap_err();
            assert!(error.to_string().contains("symbolic link"), "{error}");
            fs::remove_file(source.join("link")).unwrap();
        }
    }

    #[test]
    fn the_argument_names_a_source_and_a_target() {
        assert_eq!(
            "/mnt/a=b/skills=.claude/skills".parse::<HomeSource>(),
            Ok(HomeSource {
                source: "/mnt/a=b/skills".into(),
                target: ".claude/skills".into(),
            })
        );
        for invalid in ["/mnt/skills", "=.gitconfig", "/mnt/x=", "/mnt/x=../y"] {
            assert!(invalid.parse::<HomeSource>().is_err(), "{invalid}");
        }
    }
}
