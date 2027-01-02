//! The local files of the components of catalog sets: the slots that a set
//! component declares and the owner fills, in the set's entry of
//! `catalog-sets.yaml`, with a file or a directory of this computer.
//!
//! Only this module reads them, and only on the owner's computer. The content
//! goes into the component's `files/` of the composed catalogue, so the
//! server and the controllers see plain files. Before a chosen set is
//! composed, [`strip`] takes the content of its slots out of the approved
//! copy, and [`fill`] puts what is on the disk now back in; a set that is
//! left out keeps what it was approved with.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use narsor_catalog::layout::place_of;
use narsor_catalog::sets::store::SET_META_FILE;
use narsor_catalog::sets::SetMeta;
use narsor_catalog::validate::ValidationProblem;
use narsor_model::domain::runtime_catalog::{
    is_at_or_below, is_relative_inside, is_usable_slot_target, local_file_slots, LocalFileSlot,
    COMPONENT_FILES_DIR, MAX_COMPONENT_START_BYTES,
};
use narsor_shared::catalog_paths::{COMPONENTS_DIR, COMPONENT_FILE};

use crate::choice::{Choice, Selection};
use crate::compose::{has_same_origin, registrations, sets_of, FetchedSet};
use crate::files::{set_dir, FileEntry, Files};
use crate::folder::is_of_an_editor;
use crate::overview::{LocalFileState, LocalFileView};
use crate::shown::Shown;

/// What [`fill`] found.
#[derive(Default)]
pub(crate) struct Filled {
    /// One view for each declared slot of each chosen set.
    pub views: Vec<LocalFileView>,
    /// The mappings that no slot uses.
    pub warnings: Vec<Shown>,
    /// What blocks the approval, on the `component.yaml` of the component.
    pub problems: Vec<ValidationProblem>,
}

/// The targets of the slots that the `component.yaml` `file` declares and
/// that can hold content.
pub(crate) fn slot_targets(file: &FileEntry) -> Vec<String> {
    local_file_slots(&String::from_utf8_lossy(&file.bytes.0))
        .unwrap_or_default()
        .into_iter()
        .map(|slot| slot.to)
        .filter(|to| is_usable_slot_target(to))
        .collect()
}

/// Whether `path`, below the folder of a component, is content of one of the
/// slot targets `targets`.
pub(crate) fn is_in_slot(path: &str, targets: &[String]) -> bool {
    path.strip_prefix(COMPONENT_FILES_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|below| targets.iter().any(|to| is_at_or_below(below, to)))
}

/// Takes the content of every slot that the copy of the set `prefix` in
/// `files` declares out of it.
pub(crate) fn strip(files: &mut Files, prefix: &str) {
    for (component, file) in component_files_of(files, prefix) {
        let targets = slot_targets(&file);
        if targets.is_empty() {
            continue;
        }
        let dir = format!("{}/", component_dir(prefix, &component));
        files.retain(|path, _| {
            !path
                .strip_prefix(&dir)
                .is_some_and(|below| is_in_slot(below, &targets))
        });
    }
}

/// Fills the slots of the components of each chosen set in `files` from the
/// owner's disk, as its registration in `files` maps them. `fetched` are the
/// copies of this computer, whose own files a slot may not overlap.
pub(crate) fn fill(
    files: &mut Files,
    fetched: &BTreeMap<String, FetchedSet>,
    selection: &Selection,
    home: Option<&Path>,
) -> Filled {
    let mut filled = Filled::default();
    for (prefix, set) in sets_of(registrations(files)) {
        let has_copy = files
            .keys()
            .any(|path| path.starts_with(&format!("{}/", set_dir(&prefix))));
        if !has_copy || !selection.includes(&Choice::Set(prefix.clone())) {
            continue;
        }
        let declared: BTreeMap<String, Vec<LocalFileSlot>> = component_files_of(files, &prefix)
            .into_iter()
            .filter_map(|(component, file)| {
                let text = String::from_utf8_lossy(&file.bytes.0).into_owned();
                Some((component, local_file_slots(&text).ok()?))
            })
            .collect();
        for (component, mapped) in &set.local_files {
            for slot in mapped.keys() {
                let used = declared
                    .get(component)
                    .is_some_and(|slots| slots.iter().any(|declared| declared.name == *slot));
                if !used {
                    filled.warnings.push(Shown::line(format!(
                        "`sets.{prefix}.local_files.{component}.{slot}`: the set declares no \
                         slot '{slot}' for component '{component}'"
                    )));
                }
            }
        }
        // Only a fetched copy of the commit that was composed holds the git
        // files of these declarations; an older one can have a file that a
        // newer commit moved into a slot.
        let commit = |files: &Files| set_commit(files, &prefix);
        let git = fetched
            .get(&prefix)
            .filter(|copy| has_same_origin(&copy.registration, &set))
            .filter(|copy| commit(&copy.files) == commit(files))
            .map(|copy| &copy.files);
        for (component, slots) in &declared {
            if slots.is_empty() {
                continue;
            }
            let mapped = set.local_files.get(component);
            let mut slot_filler = Component {
                prefix: &prefix,
                name: component,
                dir: component_dir(&prefix, component),
                home,
                filled: &mut filled,
            };
            slot_filler.fill(files, git, slots, mapped);
        }
    }
    filled
}

/// One component of a set while its slots are filled.
struct Component<'a> {
    prefix: &'a str,
    name: &'a str,
    /// Its folder in the catalogue.
    dir: String,
    home: Option<&'a Path>,
    filled: &'a mut Filled,
}

impl Component<'_> {
    fn fill(
        &mut self,
        files: &mut Files,
        git: Option<&Files>,
        slots: &[LocalFileSlot],
        mapped: Option<&BTreeMap<String, String>>,
    ) {
        let qualified = format!("{}/{}", self.prefix, self.name);
        let files_dir = format!("{}/{COMPONENT_FILES_DIR}/", self.dir);
        // The model refuses such a declaration; its problem is enough.
        let is_declared_well = slots.iter().enumerate().all(|(index, slot)| {
            is_usable_slot_target(&slot.to)
                && slots[..index].iter().all(|other| {
                    !is_at_or_below(&slot.to, &other.to) && !is_at_or_below(&other.to, &slot.to)
                })
        });
        // The files of the set itself, before any slot is filled.
        let own: BTreeSet<String> = files
            .keys()
            .chain(git.into_iter().flat_map(|git| git.keys()))
            .filter_map(|path| path.strip_prefix(&files_dir))
            .map(str::to_string)
            .collect();
        let mut budget = MAX_COMPONENT_START_BYTES.saturating_sub(self.used(files));
        for slot in slots {
            let local = mapped.and_then(|mapped| mapped.get(&slot.name));
            let at = format!(
                "set '{}', component '{}', slot '{}'",
                self.prefix, self.name, slot.name
            );
            let key = format!(
                "sets.{}.local_files.{}.{}",
                self.prefix, self.name, slot.name
            );
            let state = if !is_declared_well {
                LocalFileState::Problem
            } else if own
                .iter()
                .any(|path| is_at_or_below(path, &slot.to) || is_at_or_below(&slot.to, path))
            {
                self.problem(format!(
                    "{at}: the target '{}' overlaps files of the folder '{COMPONENT_FILES_DIR}' \
                     of the component; the set may not have files there",
                    slot.to
                ))
            } else {
                match local {
                    None => self.absent(
                        slot,
                        format!("{at}: no local path is mapped; add `{key}` to catalog-sets.yaml"),
                    ),
                    Some(local) => {
                        match read_slot(local, self.home, &slot.to, &qualified, &mut budget) {
                            Ok(None) => self.absent(
                                slot,
                                format!(
                                    "{at}: the local path '{local}' does not exist; create it, or \
                                 correct `{key}` in catalog-sets.yaml"
                                ),
                            ),
                            Ok(Some(read)) => self.insert(files, &files_dir, &at, read),
                            Err(problem) => self.problem(format!("{at}: {problem}")),
                        }
                    }
                }
            };
            self.filled.views.push(LocalFileView {
                set: Shown::line(self.prefix),
                component: Shown::line(&qualified),
                slot: Shown::line(&slot.name),
                target: Shown::line(&slot.to),
                local_path: local.map(Shown::line),
                state,
            });
        }
    }

    /// The bytes of the files and of the `start` script of the component in
    /// `files`.
    fn used(&self, files: &Files) -> u64 {
        let below =
            |path: &str| -> Option<&FileEntry> { files.get(&format!("{}/{path}", self.dir)) };
        let files_dir = format!("{}/{COMPONENT_FILES_DIR}/", self.dir);
        let content: u64 = files
            .iter()
            .filter(|(path, _)| path.starts_with(&files_dir))
            .map(|(_, file)| file.bytes.0.len() as u64)
            .sum();
        let config = below(COMPONENT_FILE)
            .and_then(|file| serde_yaml::from_slice::<serde_yaml::Value>(&file.bytes.0).ok());
        let start = match config.as_ref().and_then(|config| config.get("start")) {
            Some(serde_yaml::Value::String(path)) => {
                below(path).map_or(0, |file| file.bytes.0.len() as u64)
            }
            Some(inline) => inline
                .get("inline")
                .and_then(serde_yaml::Value::as_str)
                .map_or(0, |text| text.len() as u64),
            None => 0,
        };
        content + start
    }

    fn insert(
        &mut self,
        files: &mut Files,
        files_dir: &str,
        at: &str,
        read: Vec<(String, FileEntry)>,
    ) -> LocalFileState {
        let placed: Vec<(String, FileEntry)> = read
            .into_iter()
            .map(|(path, file)| (format!("{files_dir}{path}"), file))
            .collect();
        if let Some((path, _)) = placed.iter().find(|(path, _)| place_of(path).is_err()) {
            let below = path.strip_prefix(files_dir).unwrap_or(path);
            return self.problem(format!("{at}: '{below}' is not a usable path"));
        }
        files.extend(placed);
        LocalFileState::Mapped
    }

    fn absent(&mut self, slot: &LocalFileSlot, problem: String) -> LocalFileState {
        if slot.optional {
            return LocalFileState::UnmappedOptional;
        }
        self.refuse(problem);
        LocalFileState::Missing
    }

    fn problem(&mut self, problem: String) -> LocalFileState {
        self.refuse(problem);
        LocalFileState::Problem
    }

    fn refuse(&mut self, problem: String) {
        let file = format!("{}/{COMPONENT_FILE}", self.dir);
        self.filled
            .problems
            .push(ValidationProblem::of_file(&file, problem));
    }
}

/// The commit of the copy of the set `prefix` in `files`.
fn set_commit(files: &Files, prefix: &str) -> Option<String> {
    let meta = files.get(&format!("{}/{SET_META_FILE}", set_dir(prefix)))?;
    let meta: SetMeta = serde_json::from_slice(&meta.bytes.0).ok()?;
    Some(meta.commit)
}

/// `sets/<prefix>/components/<component>`.
fn component_dir(prefix: &str, component: &str) -> String {
    format!("{}/{COMPONENTS_DIR}/{component}", set_dir(prefix))
}

/// The `component.yaml` of each component of the set `prefix` in `files`, by
/// the plain name of the component.
pub(crate) fn component_files_of(files: &Files, prefix: &str) -> Vec<(String, FileEntry)> {
    let start = format!("{}/{COMPONENTS_DIR}/", set_dir(prefix));
    let end = format!("/{COMPONENT_FILE}");
    files
        .iter()
        .filter_map(|(path, file)| {
            let component = path.strip_prefix(&start)?.strip_suffix(&end)?;
            (!component.contains('/')).then(|| (component.to_string(), file.clone()))
        })
        .collect()
}

/// Reads the local path `local` that fills a slot with the target `to` of the
/// component `component`. `None`: the path does not exist. The files come with
/// their path below the files of the component. `budget` holds the bytes the
/// component may still have, and goes down by what is read.
///
/// The path itself is followed wherever it leads: the owner named it. Inside
/// a directory, a symbolic link is followed only when its target is inside
/// the directory too; editor files and `.git` are left out, as in the
/// catalogue folder.
pub(crate) fn read_slot(
    local: &str,
    home: Option<&Path>,
    to: &str,
    component: &str,
    budget: &mut u64,
) -> Result<Option<Vec<(String, FileEntry)>>, String> {
    let Some((path, metadata)) = locate(local, home)? else {
        return Ok(None);
    };
    let mut reader = Reader {
        local,
        component,
        budget,
        files: Vec::new(),
    };
    if metadata.is_file() {
        reader.file(&path, &metadata, to.to_string(), "")?;
    } else {
        reader.directory(&path, to)?;
    }
    Ok(Some(reader.files))
}

/// Finds the local path `local` that fills a slot, with `~/` replaced by the
/// home directory: the path and its metadata, or `None` when it does not
/// exist. The approval and the set editor both ask this, so that the editor
/// accepts exactly the paths that the approval reads.
pub(crate) fn locate(
    local: &str,
    home: Option<&Path>,
) -> Result<Option<(PathBuf, Metadata)>, String> {
    let path = expand(local, home)?;
    let metadata = match fs::metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("'{local}' cannot be read: {error}")),
        Ok(metadata) => metadata,
    };
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(format!("'{local}' is not a regular file or a directory"));
    }
    Ok(Some((path, metadata)))
}

/// `local` with `~/` replaced by the home directory.
fn expand(local: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    match local.strip_prefix("~/") {
        None => Ok(PathBuf::from(local)),
        Some(rest) => home.map(|home| home.join(rest)).ok_or_else(|| {
            format!("'{local}' needs the home directory, which is not known: HOME is not set")
        }),
    }
}

struct Reader<'a> {
    local: &'a str,
    component: &'a str,
    budget: &'a mut u64,
    files: Vec<(String, FileEntry)>,
}

impl Reader<'_> {
    /// Reads the file at `path` as `target`; `shown` is its path below the
    /// mapped directory, empty for a mapped file.
    fn file(
        &mut self,
        path: &Path,
        metadata: &Metadata,
        target: String,
        shown: &str,
    ) -> Result<(), String> {
        let named = self.named(shown);
        let too_large = || {
            format!(
                "component '{}': the files, the local files and the 'start' script have more \
                 than {} KiB together",
                self.component,
                MAX_COMPONENT_START_BYTES / 1024
            )
        };
        if metadata.len() > *self.budget {
            return Err(too_large());
        }
        let content = fs::read(path).map_err(|error| format!("{named} cannot be read: {error}"))?;
        let Some(left) = self.budget.checked_sub(content.len() as u64) else {
            return Err(too_large());
        };
        *self.budget = left;
        let executable = metadata.permissions().mode() & 0o100 != 0;
        self.files
            .push((target, FileEntry::new(content, executable)));
        Ok(())
    }

    /// Reads the directory at `path` into `to`.
    fn directory(&mut self, path: &Path, to: &str) -> Result<(), String> {
        let unreadable =
            |error: std::io::Error| format!("'{}' cannot be read: {error}", self.local);
        let root = path.canonicalize().map_err(unreadable)?;
        // The directories to read: where, the path below the mapped directory,
        // and the directories above it on that path, to find a loop.
        let mut pending = vec![(root.clone(), String::new(), vec![root.clone()])];
        while let Some((dir, shown, above)) = pending.pop() {
            let entries = fs::read_dir(&dir)
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(|error| format!("{} cannot be read: {error}", self.named(&shown)))?;
            let mut entries: Vec<_> = entries;
            entries.sort_by_key(fs::DirEntry::file_name);
            let mut inner = Vec::new();
            for entry in entries {
                let Ok(name) = entry.file_name().into_string() else {
                    return Err(format!("{}: a file name is not UTF-8", self.named(&shown)));
                };
                if is_of_an_editor(&name) || name.eq_ignore_ascii_case(".git") {
                    continue;
                }
                let relative = if shown.is_empty() {
                    name
                } else {
                    format!("{shown}/{name}")
                };
                let named = self.named(&relative);
                if !is_relative_inside(&relative) {
                    return Err(format!("{named} is not a usable path"));
                }
                let mut place = entry.path();
                let mut metadata = entry
                    .metadata()
                    .map_err(|error| format!("{named} cannot be read: {error}"))?;
                if metadata.is_symlink() {
                    place = place
                        .canonicalize()
                        .map_err(|_| format!("the link {named} leads nowhere"))?;
                    if !place.starts_with(&root) {
                        return Err(format!(
                            "the link {named} leads outside '{}'; only links to files inside \
                             it are followed",
                            self.local
                        ));
                    }
                    metadata = fs::metadata(&place)
                        .map_err(|error| format!("{named} cannot be read: {error}"))?;
                }
                if metadata.is_dir() {
                    let place = place
                        .canonicalize()
                        .map_err(|error| format!("{named} cannot be read: {error}"))?;
                    if above.contains(&place) {
                        return Err(format!(
                            "the link {named} leads back to a directory above it, a loop"
                        ));
                    }
                    let mut above = above.clone();
                    above.push(place.clone());
                    inner.push((place, relative, above));
                } else if metadata.is_file() {
                    self.file(&place, &metadata, format!("{to}/{relative}"), &relative)?;
                } else {
                    return Err(format!(
                        "{named} is not a regular file, a directory or a link"
                    ));
                }
            }
            // In name order: the first problem is the same each time.
            pending.extend(inner.into_iter().rev());
        }
        Ok(())
    }

    /// How a message names the entry `shown` of the mapped path.
    fn named(&self, shown: &str) -> String {
        if shown.is_empty() {
            format!("'{}'", self.local)
        } else {
            format!("'{shown}' in '{}'", self.local)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use super::*;

    const ENOUGH: u64 = 512 * 1024;

    /// A home directory in a temporary directory, removed when dropped.
    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("narsor-home-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }

        fn write(&self, path: &str, text: &str) -> &Self {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
            self
        }

        fn link(&self, path: &str, target: impl AsRef<Path>) -> &Self {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            symlink(target, file).unwrap();
            self
        }

        fn read(
            &self,
            local: &str,
            budget: &mut u64,
        ) -> Result<Option<Vec<(String, FileEntry)>>, String> {
            read_slot(local, Some(&self.0), "to", "team/claude-home", budget)
        }

        fn files(&self, local: &str) -> Vec<(String, String, bool)> {
            let read = self.read(local, &mut ENOUGH.clone()).unwrap().unwrap();
            let mut files: Vec<_> = read
                .into_iter()
                .map(|(path, file)| {
                    (
                        path,
                        String::from_utf8(file.bytes.0.to_vec()).unwrap(),
                        file.executable,
                    )
                })
                .collect();
            files.sort();
            files
        }

        fn problem(&self, local: &str) -> String {
            refused(self.read(local, &mut ENOUGH.clone()))
        }
    }

    fn refused(read: Result<Option<Vec<(String, FileEntry)>>, String>) -> String {
        match read {
            Err(problem) => problem,
            Ok(_) => panic!("not refused"),
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_mapped_file_goes_to_the_target_of_the_slot() {
        let home = Home::new();
        home.write(".claude/AGENTS.md", "# Mine\n");

        assert_eq!(
            home.files("~/.claude/AGENTS.md"),
            [("to".to_string(), "# Mine\n".to_string(), false)]
        );
    }

    #[test]
    fn a_mapped_directory_keeps_its_paths_modes_and_inside_links() {
        let home = Home::new();
        home.write("skills/a/b/nested.md", "nested\n")
            .write("skills/run.sh", "run\n")
            .link("skills/alias.md", "a/b/nested.md")
            .link("skills/same", "a")
            .write("skills/notes.md~", "")
            .write("skills/.#lock", "")
            .write("skills/.git/config", "");
        let run = home.0.join("skills/run.sh");
        std::fs::set_permissions(run, std::fs::Permissions::from_mode(0o755)).unwrap();

        let files = home.files("~/skills");

        let expected = [
            ("to/a/b/nested.md", "nested\n", false),
            ("to/alias.md", "nested\n", false),
            ("to/run.sh", "run\n", true),
            ("to/same/b/nested.md", "nested\n", false),
        ]
        .map(|(path, text, executable)| (path.to_string(), text.to_string(), executable));
        assert_eq!(files, expected);
    }

    #[test]
    fn a_mapped_path_that_is_a_link_is_followed_even_outside_the_home() {
        let home = Home::new();
        let elsewhere = Home::new();
        elsewhere.write("skills/x.md", "x\n");
        home.link("skills", elsewhere.0.join("skills"));

        assert_eq!(
            home.files("~/skills"),
            [("to/x.md".to_string(), "x\n".to_string(), false)]
        );
    }

    #[test]
    fn a_link_out_of_the_directory_a_loop_or_a_special_file_is_a_problem() {
        let outside = Home::new();
        outside.write("secret", "s\n");
        for (case, prepare, named) in [
            (
                "a link out",
                Box::new(|home: &Home| {
                    home.link("skills/out", outside.0.join("secret"));
                }) as Box<dyn Fn(&Home)>,
                "'out'",
            ),
            (
                "a link to itself",
                Box::new(|home: &Home| {
                    home.link("skills/loop", ".");
                }),
                "'loop'",
            ),
            (
                "a cycle of siblings",
                Box::new(|home: &Home| {
                    home.link("skills/x/l1", "../y").link("skills/y/l2", "../x");
                }),
                "'x/l1/l2'",
            ),
            (
                "a FIFO",
                Box::new(|home: &Home| {
                    let fifo = std::ffi::CString::new(home.0.join("skills/pipe").to_str().unwrap())
                        .unwrap();
                    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
                }),
                "'pipe'",
            ),
        ] {
            let home = Home::new();
            home.write("skills/ok.md", "ok\n");
            prepare(&home);

            let problem = home.problem("~/skills");

            assert!(problem.contains(named), "{case}: {problem}");
        }
    }

    #[test]
    fn content_above_the_budget_is_a_problem_that_names_the_component() {
        let home = Home::new();
        for index in 0..6 {
            home.write(&format!("big/{index}"), &"x".repeat(100 * 1024));
        }
        let mut budget = ENOUGH;

        let problem = refused(home.read("~/big", &mut budget));

        assert!(
            problem.contains("component 'team/claude-home'") && problem.contains("512 KiB"),
            "{problem}"
        );
    }

    #[test]
    fn a_missing_path_is_absent_and_a_home_path_without_a_home_is_a_problem() {
        let home = Home::new();

        assert!(home
            .read("~/nothing", &mut ENOUGH.clone())
            .unwrap()
            .is_none());
        assert!(home
            .read("/no/such/narsor/path", &mut ENOUGH.clone())
            .unwrap()
            .is_none());
        let problem = refused(read_slot("~/x", None, "to", "team/c", &mut ENOUGH.clone()));
        assert!(problem.contains("HOME"), "{problem}");
    }
}
