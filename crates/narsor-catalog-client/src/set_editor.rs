//! The editor of one catalog set: the form, its checks, the read of the set
//! file, and the save into `catalog-sets.yaml`.
//!
//! The TUI, `narsor-web` and `narsor-cli` are thin clients of this module. It
//! is the only code that adds or changes a set entry; it never shows, keeps or
//! writes the value of a secret. A value goes to the instance with the
//! secret routes of the server, which a client calls itself.
//!
//! ```text
//! open_set -> form + stamp
//!   read_set(form)  -> waits for the fetch consent, or: slots + secrets
//!   save_set(form, stamp) -> checks, stamp, one entry of the file as text
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use narsor_catalog::digest::sha256_hex;
use narsor_catalog::domain::catalog_set::{
    is_usable_local_path, set_prefix_problem, RegisteredSet, Registrations, OWNER_ORIGIN,
};
use narsor_catalog::git::owner::Prompts;
use narsor_catalog::sets::SetSync;
use narsor_model::domain::runtime_catalog::local_file_slots;
use narsor_protocol::controller::{SecretRuntime, SecretsView};
use narsor_shared::git::{check_git_remote, has_login, RemoteWording};
use serde::{Deserialize, Serialize};

use crate::client::{blocking, guard, CatalogueClient};
use crate::consent::{registration_id, waiting_registrations, ConsentId, Waiting};
use crate::error::{Error, FieldProblem};
use crate::facts::Facts;
use crate::files::{read_tree, set_dir, FileEntry};
use crate::folder::{self, Change, REGISTRATIONS};
use crate::local_files::{component_files_of, locate};
use crate::overview::LocalFileState;
use crate::registrations_text::with_entry;
use crate::secrets::declared_secrets_of;
use crate::shown::Shown;

/// The values of the form of a set: the entry of `catalog-sets.yaml` that the
/// editor shows. The fetch `secret` of an entry is not part of it and stays
/// as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetForm {
    pub prefix: String,
    pub url: String,
    #[serde(rename = "ref", default)]
    pub git_ref: Option<String>,
    pub file: String,
    #[serde(default)]
    pub credentials: Vec<String>,
    /// Component, then slot, then the local path.
    #[serde(default)]
    pub local_files: BTreeMap<String, BTreeMap<String, String>>,
}

impl SetForm {
    fn of(set: &RegisteredSet) -> Self {
        Self {
            prefix: set.prefix.clone(),
            url: set.url.clone(),
            git_ref: set.git_ref.clone(),
            file: set.file.clone(),
            credentials: set.credentials.clone(),
            local_files: set.local_files.clone(),
        }
    }

    /// The registration that the form means. A blank `ref` is no `ref`, and a
    /// slot without a path is no mapping.
    fn set(&self) -> RegisteredSet {
        let mut local_files: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (component, slots) in &self.local_files {
            for (slot, path) in slots.iter().filter(|(_, path)| !path.trim().is_empty()) {
                local_files
                    .entry(component.clone())
                    .or_default()
                    .insert(slot.clone(), path.trim().to_string());
            }
        }
        RegisteredSet {
            prefix: self.prefix.trim().to_string(),
            url: self.url.trim().to_string(),
            git_ref: self
                .git_ref
                .as_ref()
                .map(|git_ref| git_ref.trim().to_string())
                .filter(|git_ref| !git_ref.is_empty()),
            file: self.file.trim().to_string(),
            secret: None,
            credentials: self
                .credentials
                .iter()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect(),
            local_files,
        }
    }
}

/// What the file `catalog-sets.yaml` was when the editor opened. A save
/// refuses when the file is not the same now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SetStamp(String);

impl SetStamp {
    const NO_FILE: &'static str = "no file";

    fn of(file: Option<&FileEntry>) -> Self {
        Self(match file {
            Some(file) => sha256_hex(&file.bytes.0),
            None => Self::NO_FILE.to_string(),
        })
    }
}

/// A form for a new set, or for an existing one, with the stamp of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenedSet {
    pub form: SetForm,
    pub is_new: bool,
    pub stamp: SetStamp,
}

/// The answer to a read of the set file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetRead {
    /// The fetch waits for the consent of the owner (the one of a check).
    /// Nothing was fetched.
    Waiting(Waiting),
    Read(SetPreview),
}

/// What the set file declares that the owner must fill or give.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetPreview {
    /// The name in the set file.
    pub name: Shown,
    pub slots: Vec<SlotView>,
    pub secrets: Vec<SetSecret>,
}

/// One slot of a component of the set, with the path of the form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlotView {
    pub component: Shown,
    pub slot: Shown,
    pub target: Shown,
    pub optional: bool,
    /// The path of the form; `None`: no file.
    pub path: Option<Shown>,
    /// Why the path cannot be used now, with the name of the slot.
    pub problem: Option<Shown>,
    /// What the approval makes of the slot with this path.
    pub state: LocalFileState,
}

/// One secret that the set needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetSecret {
    pub name: Shown,
    /// Who gets the value.
    pub runtime: SecretRuntime,
    /// The items that name it.
    pub items: Vec<Shown>,
    /// Whether the instance has a value; `None`: not known. It has no value
    /// of the secret, and no field that can hold one.
    pub has_value: Option<bool>,
}

impl SetPreview {
    /// The preview with the state of each secret from `view`, which a client
    /// reads from its instance. A store whose names are not known gives
    /// `None`.
    pub fn with_state(mut self, view: &SecretsView) -> Self {
        for secret in &mut self.secrets {
            let knows = view
                .stores
                .iter()
                .any(|store| store.runtime == secret.runtime && store.problem.is_none());
            secret.has_value = knows.then(|| {
                view.stored.iter().any(|stored| {
                    stored.runtime == secret.runtime && stored.name == secret.name.as_str()
                })
            });
        }
        self
    }
}

/// A saved set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedSet {
    pub prefix: Shown,
    /// What the save allowed and the owner should know: an optional slot
    /// whose path does not exist, or a mapping of a slot that the set does not
    /// declare.
    pub warnings: Vec<Shown>,
}

/// The slots that a read of the set file found.
#[derive(Debug, Clone)]
pub(crate) struct LastRead {
    /// Which values of the form the read was for.
    key: (String, String, Option<String>, String),
    slots: Vec<Slot>,
}

#[derive(Debug, Clone)]
struct Slot {
    component: String,
    name: String,
    target: String,
    optional: bool,
}

fn read_key(set: &RegisteredSet) -> (String, String, Option<String>, String) {
    (
        set.prefix.clone(),
        set.url.clone(),
        set.git_ref.clone(),
        set.file.clone(),
    )
}

/// How a save treats the slots.
enum Slots {
    /// Those that a read found.
    Declared(Vec<Slot>),
    /// None is known: the paths of the form are checked alone.
    Unread,
    /// The last read was for other values of the form.
    Stale,
}

impl CatalogueClient {
    /// The form of a new set (`prefix` is `None`) or of the set `prefix`,
    /// with the stamp of `catalog-sets.yaml`.
    pub async fn open_set(&self, prefix: Option<&str>) -> Result<OpenedSet, Error> {
        let folder = self.owner_folder_path();
        let prefix = prefix.map(str::to_string);
        blocking(move || {
            require_folder(&folder)?;
            let file = folder::read_file(&folder, REGISTRATIONS).map_err(Error::disk)?;
            let stamp = SetStamp::of(file.as_ref());
            let Some(prefix) = prefix else {
                return Ok(OpenedSet {
                    form: SetForm::default(),
                    is_new: true,
                    stamp,
                });
            };
            if prefix == OWNER_ORIGIN {
                return Err(field(
                    "prefix",
                    format!("`{OWNER_ORIGIN}` is your own catalogue, not a set"),
                ));
            }
            let set = registered(file.as_ref())?
                .into_iter()
                .find(|set| set.prefix == prefix)
                .ok_or_else(|| {
                    field(
                        "prefix",
                        format!("`{prefix}` is not in {REGISTRATIONS}, so it cannot be edited"),
                    )
                })?;
            Ok(OpenedSet {
                form: SetForm::of(&set),
                is_new: false,
                stamp,
            })
        })
        .await
    }

    /// Reads the set file of the form with the owner's git access, when the
    /// fetch has the consent that a check needs; else it says so and fetches
    /// nothing. The copy is a scratch copy: it is removed at once, and no
    /// check or approval sees it.
    pub async fn read_set(
        &self,
        form: &SetForm,
        is_new: bool,
        prompts: Prompts,
    ) -> Result<SetRead, Error> {
        let folder = self.owner_folder_path();
        let set = form.set();
        {
            let (folder, set) = (folder.clone(), set.clone());
            blocking(move || {
                require_folder(&folder)?;
                let file = folder::read_file(&folder, REGISTRATIONS).map_err(Error::disk)?;
                checked(&set, is_new, &registered(file.as_ref())?)
            })
            .await?;
        }
        let situation = self.present().await?;
        let id = registration_id(&set);
        if !situation.state.consents.contains(&id.0) {
            let mut waiting = waiting_registrations(std::iter::once(&set), &BTreeSet::new());
            return Ok(SetRead::Waiting(waiting.remove(0)));
        }
        let fetcher = (self.inner.options.fetcher)(prompts, self.stop_token());
        let target = situation.status.target.clone();
        let scratch = situation
            .store
            .paths
            .dir()
            .join(format!("editor-{}", uuid::Uuid::new_v4().simple()));
        let home = self.inner.options.home.clone();
        let read = {
            let set = set.clone();
            blocking(move || {
                let _scratch = Scratch(scratch.clone());
                let sync = SetSync::new(&scratch, fetcher);
                sync.sync_one(&set, Utc::now()).map_err(|problems| {
                    Error::Refused(problems.iter().map(Shown::line).collect())
                })?;
                let copy = sync
                    .store()
                    .resolve(&set.prefix)
                    .map_err(Error::disk)?
                    .ok_or_else(|| Error::refused("the set file was not read"))?;
                let files = read_tree(&copy, &set_dir(&set.prefix)).map_err(Error::disk)?;
                let name = sync
                    .store()
                    .current(&set.prefix)
                    .map_err(Error::disk)?
                    .map(|meta| meta.name)
                    .unwrap_or_default();
                let mut slots = Vec::new();
                for (component, file) in component_files_of(&files, &set.prefix) {
                    let text = String::from_utf8_lossy(&file.bytes.0).into_owned();
                    let declared = local_file_slots(&text).map_err(|problem| {
                        Error::refused(format!("component '{component}': {problem}"))
                    })?;
                    slots.extend(declared.into_iter().map(|slot| Slot {
                        component: component.clone(),
                        name: slot.name,
                        target: slot.to,
                        optional: slot.optional,
                    }));
                }
                slots.sort_by(|a, b| (&a.component, &a.name).cmp(&(&b.component, &b.name)));
                let staged = situation.store.stage(&files)?;
                let facts = Facts::read(&staged.dir, &files);
                let mut secrets: BTreeMap<(SecretRuntime, String), Vec<Shown>> = BTreeMap::new();
                for declared in declared_secrets_of(&facts, target.as_ref(), Some(&set.prefix)) {
                    secrets.insert(
                        (declared.runtime, declared.name.as_str().to_string()),
                        declared.items,
                    );
                }
                for name in &set.credentials {
                    secrets
                        .entry((SecretRuntime::Runner, name.clone()))
                        .or_default()
                        .push(Shown::line("registration of the set"));
                }
                Ok((Shown::line(name), slots, secrets))
            })
            .await?
        };
        let (name, slots, secrets) = read;
        let preview = SetPreview {
            name,
            slots: slots
                .iter()
                .map(|slot| slot_view(slot, &set, home.as_deref()))
                .collect(),
            secrets: secrets
                .into_iter()
                .map(|((runtime, name), items)| SetSecret {
                    name: Shown::line(name),
                    runtime,
                    items,
                    has_value: None,
                })
                .collect(),
        };
        *guard(&self.inner.last_read) = Some(LastRead {
            key: read_key(&set),
            slots,
        });
        Ok(SetRead::Read(preview))
    }

    /// Records the consent of the owner for the fetch that `waiting` showed
    /// for `form`: the same record that a check of the set uses.
    pub async fn agree_fetch(&self, form: &SetForm, seen: &ConsentId) -> Result<(), Error> {
        let set = form.set();
        if registration_id(&set) != *seen {
            return Err(Error::Changed);
        }
        let problems = field_problems(&set, true);
        // The prefix may be taken already: only the address and ref matter.
        let problems: Vec<_> = problems
            .into_iter()
            .filter(|problem| ["url", "ref"].contains(&problem.field.as_str()))
            .collect();
        if !problems.is_empty() {
            return Err(Error::Fields(problems));
        }
        let status = self.status().await?;
        self.store(&status.instance_id)
            .update(|state| {
                state.consents.insert(seen.0.clone());
            })
            .map_err(Error::from)
    }

    /// Saves the form as the entry of its set, after the read of its set file
    /// (`read_set`) with the same prefix, address, `ref` and file. `stamp` is
    /// the one of [`Self::open_set`].
    pub async fn save_set(
        &self,
        form: &SetForm,
        is_new: bool,
        stamp: &SetStamp,
    ) -> Result<SavedSet, Error> {
        let set = form.set();
        let slots = match guard(&self.inner.last_read).clone() {
            Some(read) if read.key == read_key(&set) => Slots::Declared(read.slots),
            _ => Slots::Stale,
        };
        self.save(set, is_new, stamp, slots).await
    }

    /// [`Self::save_set`] for `narsor-cli`, when the set file was not read
    /// because the fetch waits for the consent of the owner. Each path of the
    /// form must be usable and exist; the slots are not known, so the
    /// approval refuses a required slot with no file.
    pub async fn save_set_unread(
        &self,
        form: &SetForm,
        is_new: bool,
        stamp: &SetStamp,
    ) -> Result<SavedSet, Error> {
        self.save(form.set(), is_new, stamp, Slots::Unread).await
    }

    async fn save(
        &self,
        set: RegisteredSet,
        is_new: bool,
        stamp: &SetStamp,
        slots: Slots,
    ) -> Result<SavedSet, Error> {
        let folder = self.owner_folder_path();
        let home = self.inner.options.home.clone();
        let stamp = stamp.clone();
        blocking(move || {
            require_folder(&folder)?;
            let before = folder::read_file(&folder, REGISTRATIONS).map_err(Error::disk)?;
            let old = registered(before.as_ref())?;
            let mut problems = field_problems(&set, is_new);
            problems.extend(existence_problems(&set, is_new, &old));
            let mut warnings = Vec::new();
            problems.extend(slot_problems(&set, &slots, home.as_deref(), &mut warnings));
            if !problems.is_empty() {
                return Err(Error::Fields(problems));
            }
            if SetStamp::of(before.as_ref()) != stamp {
                return Err(Error::Changed);
            }
            let text = before
                .as_ref()
                .map(|file| String::from_utf8_lossy(&file.bytes.0).into_owned())
                .unwrap_or_default();
            let written = with_entry(&text, &set).map_err(|problem| {
                Error::Fields(vec![FieldProblem::new(REGISTRATIONS, problem)])
            })?;
            let change = Change {
                path: REGISTRATIONS.to_string(),
                after: Some(FileEntry::new(
                    written.into_bytes(),
                    before.as_ref().is_some_and(|file| file.executable),
                )),
                before,
            };
            folder::apply(&folder, &[change]).map_err(|refused| {
                // The file is not what this save read: another program wrote
                // in the meantime.
                if refused
                    .iter()
                    .any(|(_, reason)| reason.contains("other content"))
                {
                    Error::Changed
                } else {
                    Error::not_written(refused)
                }
            })?;
            Ok(SavedSet {
                prefix: Shown::line(&set.prefix),
                warnings,
            })
        })
        .await
    }

    fn owner_folder_path(&self) -> PathBuf {
        self.inner.options.folder.clone()
    }
}

/// A scratch folder that goes away with this value.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn field(field: &str, reason: impl AsRef<str>) -> Error {
    Error::Fields(vec![FieldProblem::new(field, reason)])
}

fn require_folder(folder: &Path) -> Result<(), Error> {
    if folder::exists(folder) {
        return Ok(());
    }
    Err(Error::refused(format!(
        "there is no catalogue folder at {}: create one or download the approved catalogue first",
        folder.display()
    )))
}

/// The sets of the file, or the problem of the file.
fn registered(file: Option<&FileEntry>) -> Result<Vec<RegisteredSet>, Error> {
    let Some(file) = file else {
        return Ok(Vec::new());
    };
    let text = String::from_utf8_lossy(&file.bytes.0);
    match Registrations::parse(&text) {
        Ok(read) => Ok(read.sets),
        // `sets:` with nothing, or an empty file: no set.
        Err(_) if is_without_sets(&text) => Ok(Vec::new()),
        Err(problem) => Err(field(
            REGISTRATIONS,
            problem.trim_start_matches("catalog-sets.yaml: "),
        )),
    }
}

fn is_without_sets(text: &str) -> bool {
    match serde_yaml::from_str::<serde_yaml::Value>(text) {
        Ok(serde_yaml::Value::Null) => true,
        Ok(serde_yaml::Value::Mapping(map)) => {
            map.len() == 1 && map.get("sets").is_some_and(serde_yaml::Value::is_null)
        }
        _ => false,
    }
}

/// The checks of a form that need no other file. A problem names its field.
fn field_problems(set: &RegisteredSet, is_new: bool) -> Vec<FieldProblem> {
    let mut problems = Vec::new();
    if is_new {
        if let Some(problem) = set_prefix_problem(&set.prefix) {
            problems.push(FieldProblem::new("prefix", problem));
        } else if set.prefix == OWNER_ORIGIN {
            problems.push(FieldProblem::new(
                "prefix",
                format!("`{OWNER_ORIGIN}` is reserved for your own catalogue"),
            ));
        }
    }
    if set.url.is_empty() {
        problems.push(FieldProblem::new(
            "url",
            "write the address of the repository",
        ));
    } else if has_login(&set.url) {
        problems.push(FieldProblem::new(
            "url",
            "the address has a password or a token, and an approval sends the registrations of \
             the folder: write the address without a login, and use the access of your own git",
        ));
    } else if let Err(problem) = check_git_remote(&set.url, &RemoteWording::CATALOG_SET) {
        problems.push(FieldProblem::new("url", problem));
    }
    if let Some(git_ref) = &set.git_ref {
        if git_ref.starts_with('-') || git_ref.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            problems.push(FieldProblem::new(
                "ref",
                "a branch, a tag or a commit has no space, and does not start with '-'",
            ));
        }
    }
    if set.file.is_empty() {
        problems.push(FieldProblem::new(
            "file",
            "write the path of the set file in the repository",
        ));
    }
    // The other checks of an entry. Each names its field at its start.
    for problem in set.problems() {
        let Some((field, reason)) = problem.split_once(": ") else {
            continue;
        };
        let is_done = matches!(field, "prefix" | "url") || (field == "file" && reason == "blank");
        if !is_done {
            problems.push(FieldProblem::new(field, reason));
        }
    }
    problems
}

/// The checks against the sets that the file has.
fn existence_problems(
    set: &RegisteredSet,
    is_new: bool,
    old: &[RegisteredSet],
) -> Vec<FieldProblem> {
    let exists = old.iter().any(|old| old.prefix == set.prefix);
    if is_new && exists {
        vec![FieldProblem::new(
            "prefix",
            format!("`{}` is already registered", set.prefix),
        )]
    } else if !is_new && !exists {
        vec![FieldProblem::new(
            "prefix",
            format!("`{}` is not in {REGISTRATIONS}", set.prefix),
        )]
    } else {
        Vec::new()
    }
}

fn checked(set: &RegisteredSet, is_new: bool, old: &[RegisteredSet]) -> Result<(), Error> {
    let mut problems = field_problems(set, is_new);
    problems.extend(existence_problems(set, is_new, old));
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::Fields(problems))
    }
}

/// The view of one slot with its path from the form.
fn slot_view(slot: &Slot, set: &RegisteredSet, home: Option<&Path>) -> SlotView {
    let path = set
        .local_files
        .get(&slot.component)
        .and_then(|slots| slots.get(&slot.name));
    SlotView {
        component: Shown::line(&slot.component),
        slot: Shown::line(&slot.name),
        target: Shown::line(&slot.target),
        optional: slot.optional,
        path: path.map(Shown::line),
        problem: slot_problem(slot, path.map(String::as_str), home).map(Shown::line),
        state: slot_state(slot, path.map(String::as_str), home),
    }
}

/// The state of a slot as the approval names it: a path that does not exist
/// is the same as no path.
fn slot_state(slot: &Slot, path: Option<&str>, home: Option<&Path>) -> LocalFileState {
    match path.map(|path| locate(path, home)) {
        Some(Ok(Some(_))) => LocalFileState::Mapped,
        Some(Err(_)) => LocalFileState::Problem,
        None | Some(Ok(None)) if slot.optional => LocalFileState::UnmappedOptional,
        None | Some(Ok(None)) => LocalFileState::Missing,
    }
}

/// Why the path of a slot cannot be used now, naming the slot. It is the rule
/// of the approval: an optional slot can stay empty, a required one cannot.
fn slot_problem(slot: &Slot, path: Option<&str>, home: Option<&Path>) -> Option<String> {
    let at = format!("slot '{}.{}'", slot.component, slot.name);
    let Some(path) = path else {
        return (!slot.optional)
            .then(|| format!("{at} needs a file or a directory of this computer"));
    };
    match locate(path, home) {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!("{at}: the path '{path}' does not exist")),
        Err(problem) => Some(format!("{at}: {problem}")),
    }
}

/// The problems of the slots at a save. What only warns goes to `warnings`.
fn slot_problems(
    set: &RegisteredSet,
    slots: &Slots,
    home: Option<&Path>,
    warnings: &mut Vec<Shown>,
) -> Vec<FieldProblem> {
    let mut problems: Vec<FieldProblem> = Vec::new();
    match slots {
        Slots::Declared(slots) => {
            for slot in slots {
                let path = set
                    .local_files
                    .get(&slot.component)
                    .and_then(|slots| slots.get(&slot.name))
                    .map(String::as_str);
                let Some(text) = slot_problem(slot, path, home) else {
                    continue;
                };
                let key = format!("local_files.{}.{}", slot.component, slot.name);
                // An optional slot can stay empty, also with a path that is
                // not there yet.
                if slot.optional && path.is_some_and(is_usable_local_path) {
                    warnings.push(Shown::line(format!("{key}: {text}")));
                } else if problems.iter().all(|known| known.field != key) {
                    problems.push(FieldProblem::new(key, text));
                }
            }
            for (component, mapped) in &set.local_files {
                for slot in mapped.keys() {
                    let is_declared = slots
                        .iter()
                        .any(|known| known.component == *component && known.name == *slot);
                    if !is_declared {
                        warnings.push(Shown::line(format!(
                            "local_files.{component}.{slot}: the set declares no such slot; the \
                             approval will warn about it"
                        )));
                    }
                }
            }
        }
        Slots::Stale => problems.push(FieldProblem::new(
            "file",
            "read the set file again: the values changed after the last read",
        )),
        Slots::Unread => {
            for (component, mapped) in &set.local_files {
                for (slot, path) in mapped {
                    if !is_usable_local_path(path) {
                        continue;
                    }
                    let key = format!("local_files.{component}.{slot}");
                    let text = match locate(path, home) {
                        Ok(Some(_)) => continue,
                        Ok(None) => {
                            format!("slot '{component}.{slot}': the path '{path}' does not exist")
                        }
                        Err(problem) => format!("slot '{component}.{slot}': {problem}"),
                    };
                    problems.push(FieldProblem::new(key, text));
                }
            }
        }
    }
    problems
}
