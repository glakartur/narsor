//! The editor of one catalog set in the Catalogue view: `N` adds a set, `E`
//! changes the selected one.
//!
//! The rules are in [`narsor_catalog_client`] (the same code serves
//! `narsor-cli` and the web UI); this module is the form. It takes the whole
//! view and is one [`Chooser`]: the list, the description of the highlighted
//! row, and under them its fields. It has three parts:
//!
//! | part | rows of the list |
//! | --- | --- |
//! | 1 The repository and the set file | `Set`: prefix (a new set only), address, ref, set file, credentials; then `Read the set file` |
//! | 2 Linked files | one row for each slot that the set file declares, with a local path or none |
//! | 3 Secrets | one row for each secret that the set needs, with its state and a masked field |
//!
//! `Save the set` closes the list.
//!
//! * A read fetches the repository into a scratch folder with the owner's git
//!   access, only after the consent of a check (a question in this view; the
//!   consent is the one that *Check* uses). It saves nothing.
//! * After a change of the prefix, the address, the ref, the set file or the
//!   credentials the rows are *stale*: they come from the last read. Save is
//!   then not available until the next read, which keeps the typed paths.
//! * Save writes one entry of `catalog-sets.yaml` as text. A file that changed
//!   on the disk since the editor opened is not written; the values stay.
//! * The value of a secret goes to the instance by the route of
//!   `narsor-cli secret set` ([`ApiClient::control_set_secret`]) and nowhere
//!   else: it is in no file, no log and no text of this view. The field draws
//!   a `•` for each character, and it is empty after the value was stored.
//! * `Esc` closes the top layer only: the question, else the editor. What was
//!   typed is lost and nothing is written.
//!
//! Every step is a background job with a key of its own ([`CatalogueJob`]),
//! and an answer belongs to the editor that started the job: an answer for a
//! closed editor is dropped.

use crossterm::event::{KeyCode, KeyEvent};
use narsor_catalog_client::{
    Choice, ConsentId, Error, OpenedSet, Prompts, SetForm, SetPreview, SetRead, SetStamp, Waiting,
};
use narsor_protocol::controller::{
    SecretRuntime, SecretValue, SecretsView, MAX_SECRET_VALUE_BYTES,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::api::ClientError;
use crate::cli::catalog_text::{self as text, Marked};

use super::super::chooser::{self, Chooser, ChooserAction, ChooserField, ChooserItem, ListMouse};
use super::super::keymap::{self, Action, Context};
use super::super::scroll::one_line;
use super::super::style::{Role, Styles};
use super::actions::chooser_context;
use super::background::Outcome;
use super::catalogue::{key, wrap, CatalogueJob, LongText};
use super::notify::Severity;
use super::{failure_reason, Request, TaskApp};

const PREFIX: &str = "prefix";
const URL: &str = "url";
const REF: &str = "ref";
const FILE: &str = "file";
const CREDENTIALS: &str = "credentials";
const PATH: &str = "path";
const VALUE: &str = "value";

/// The most rows of the report above the list.
const REPORT_ROWS: usize = 4;

/// What a row of the list is, and so what `Enter` on it does.
#[derive(Debug, Clone, PartialEq)]
enum Row {
    /// Part 1: the fields of the entry.
    Set,
    /// Part 1: reads the set file.
    Read,
    /// Part 2: the local path of one slot.
    Slot {
        component: String,
        slot: String,
    },
    /// Part 3: the value of one secret.
    Secret {
        runtime: SecretRuntime,
        name: String,
    },
    Save,
}

/// The values that a read was made for. A change of one of them makes the
/// rows stale.
type ReadKey = (String, String, Option<String>, String, Vec<String>);

fn key_of(form: &SetForm) -> ReadKey {
    (
        form.prefix.trim().to_string(),
        form.url.trim().to_string(),
        form.git_ref
            .as_ref()
            .map(|git_ref| git_ref.trim().to_string())
            .filter(|git_ref| !git_ref.is_empty()),
        form.file.trim().to_string(),
        form.credentials.clone(),
    )
}

/// The last read of the set file.
#[derive(Debug, Clone)]
struct Read {
    key: ReadKey,
    preview: SetPreview,
}

/// The question of a fetch that waits for the consent of the owner.
#[derive(Debug, Clone)]
struct Ask {
    question: String,
    form: SetForm,
    id: ConsentId,
}

/// The editor of one catalog set, while it is open.
#[derive(Debug, Clone)]
pub struct SetEditor {
    seq: u64,
    is_new: bool,
    stamp: SetStamp,
    /// The form as it was opened: the prefix of an existing set, and the
    /// mappings of slots that no row shows.
    opened: SetForm,
    rows: Vec<Row>,
    chooser: Chooser,
    read: Option<Read>,
    /// Whether the rows were built as stale.
    built_stale: bool,
    ask: Option<Ask>,
    /// The text that the question is about.
    text: LongText,
    /// What the last step did or refused, for the top of the view.
    report: String,
}

impl SetEditor {
    pub(super) fn new(seq: u64, opened: OpenedSet) -> Self {
        let mut editor = Self {
            seq,
            is_new: opened.is_new,
            stamp: opened.stamp,
            opened: opened.form,
            rows: Vec::new(),
            chooser: Chooser::new(Vec::new()),
            read: None,
            built_stale: true,
            ask: None,
            text: LongText::default(),
            report: String::new(),
        };
        let (rows, items) = editor.layout();
        editor.rows = rows;
        editor.chooser = Chooser::new(items).enter_fields_on_activate();
        editor
    }

    /// The list, with its fields.
    pub fn chooser(&self) -> &Chooser {
        &self.chooser
    }

    /// The title of the view.
    pub fn title(&self) -> String {
        match self.is_new {
            true => "New catalog set".to_string(),
            false => format!("Edit catalog set · {}", self.opened.prefix),
        }
    }

    /// Whether the set is new.
    pub fn is_new(&self) -> bool {
        self.is_new
    }

    /// The question that is open: the fetch waits for the consent of the owner.
    pub fn question(&self) -> Option<&str> {
        self.ask.as_ref().map(|ask| ask.question.as_str())
    }

    /// The complete text that the question is about.
    pub fn question_text(&self) -> &str {
        self.text.as_str()
    }

    /// What the last step did or refused.
    pub fn report(&self) -> &str {
        &self.report
    }

    /// Whether the rows of the parts 2 and 3 are not for the values of the
    /// form now, so Save is not available.
    pub fn is_stale(&self) -> bool {
        self.read
            .as_ref()
            .is_none_or(|read| read.key != key_of(&self.form()))
    }

    /// The keys that apply now.
    pub(super) fn context(&self) -> Context {
        match self.ask {
            Some(_) => Context::CatalogueConfirm,
            None => chooser_context(&self.chooser),
        }
    }

    fn typed(&self, index: usize, name: &str) -> String {
        self.chooser
            .fields_of(index)
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.value().to_string())
            .unwrap_or_default()
    }

    /// The form as typed now: the values of part 1 and a path for each row of
    /// part 2.
    pub(super) fn form(&self) -> SetForm {
        let mut local_files = self.opened.local_files.clone();
        for (index, row) in self.rows.iter().enumerate() {
            if let Row::Slot { component, slot } = row {
                local_files
                    .entry(component.clone())
                    .or_default()
                    .insert(slot.clone(), self.typed(index, PATH));
            }
        }
        let git_ref = self.typed(0, REF);
        SetForm {
            prefix: match self.is_new {
                true => self.typed(0, PREFIX),
                false => self.opened.prefix.clone(),
            },
            url: self.typed(0, URL),
            git_ref: Some(git_ref).filter(|git_ref| !git_ref.trim().is_empty()),
            file: self.typed(0, FILE),
            credentials: self
                .typed(0, CREDENTIALS)
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect(),
            local_files,
        }
    }

    /// The rows and their entries for the last read and the values now.
    fn layout(&self) -> (Vec<Row>, Vec<ChooserItem>) {
        let stale = self.is_stale();
        let mut rows = vec![Row::Set, Row::Read];
        let mut items = vec![
            self.set_item(),
            ChooserItem::new(
                "Read the set file",
                "Fetches the repository with your git access, after you agree to it, and lists \
                 the linked files and the secrets that the set file declares. It saves nothing, \
                 and the copy is removed at once. Read again after a change of the address, the \
                 ref, the set file or the credentials.",
            ),
        ];
        if let Some(read) = &self.read {
            for slot in &read.preview.slots {
                rows.push(Row::Slot {
                    component: slot.component.to_string(),
                    slot: slot.slot.to_string(),
                });
                items.push(slot_item(slot, stale));
            }
            for secret in &read.preview.secrets {
                rows.push(Row::Secret {
                    runtime: secret.runtime,
                    name: secret.name.to_string(),
                });
                items.push(secret_item(secret, stale));
            }
        }
        rows.push(Row::Save);
        let save = ChooserItem::new(
            "Save the set",
            "Writes only the entry of this set in catalog-sets.yaml as text: the comments and the \
             other sets stay, and a new set goes to the end. The file is not written when it \
             changed on the disk since this editor opened. The set is not approved: use Check and \
             Approve in Actions after the save.",
        );
        items.push(match (&self.read, stale) {
            (None, _) => save.unavailable("read the set file first"),
            (Some(_), true) => save.unavailable("read the set file again: the values changed"),
            (Some(_), false) => save,
        });
        (rows, items)
    }

    fn set_item(&self) -> ChooserItem {
        let form = &self.opened;
        let mut item = ChooserItem::new(
            "Set",
            "Part 1 of 3. The repository of the set and its set file. The prefix names the set in \
             your catalogue and cannot change later. The address is a git address without a \
             login or a token. The ref is a branch, a tag or a commit. The set file is a path \
             in the repository. Credentials are names of task secrets that the set needs to \
             fetch its files. Nothing is written before Save.",
        );
        if self.is_new {
            item = item.with_field(
                ChooserField::text(PREFIX)
                    .required()
                    .described("the name of the set; it cannot change later")
                    .with_value(form.prefix.clone()),
            );
        }
        item.with_field(
            ChooserField::text(URL)
                .required()
                .described("a git address, without a login or a token")
                .with_value(form.url.clone()),
        )
        .with_field(
            ChooserField::text(REF)
                .described("a branch, a tag or a commit; empty: the default branch")
                .with_value(form.git_ref.clone().unwrap_or_default()),
        )
        .with_field(
            ChooserField::text(FILE)
                .required()
                .described("the path of the set file in the repository")
                .with_value(form.file.clone()),
        )
        .with_field(
            ChooserField::text(CREDENTIALS)
                .described("names of task secrets, separated by commas")
                .with_value(form.credentials.join(", ")),
        )
    }

    /// Builds the list again for the read and the values now. What was typed
    /// stays.
    fn rebuild(&mut self) {
        let (rows, items) = self.layout();
        let chooser = std::mem::replace(&mut self.chooser, Chooser::new(Vec::new()));
        self.chooser = chooser.rebuilt(items);
        self.rows = rows;
        self.built_stale = self.is_stale();
    }

    /// After a key: a change of the values makes the rows stale.
    fn sync(&mut self) {
        if self.is_stale() != self.built_stale {
            self.rebuild();
        }
    }

    fn accept_read(&mut self, form: &SetForm, preview: SetPreview) {
        let (slots, secrets) = (preview.slots.len(), preview.secrets.len());
        self.read = Some(Read {
            key: key_of(form),
            preview,
        });
        self.ask = None;
        self.text = LongText::default();
        self.report = format!(
            "The set file was read: {slots} linked file(s) and {secrets} secret(s). Nothing is \
             saved yet."
        );
        self.rebuild();
        // The keys go back to the list, where the new rows are.
        self.back_to_list();
    }

    fn ask_consent(&mut self, form: SetForm, waiting: &Waiting) {
        self.text = LongText::default();
        self.text.set(Marked::plain(text::consent(waiting)));
        self.ask = Some(Ask {
            question: text::consent_question(waiting),
            form,
            id: waiting.id.clone(),
        });
    }

    /// Shows what the client refused next to the fields it names, and in the
    /// report.
    fn refuse(&mut self, error: &Error) -> String {
        let said = match error {
            Error::Fields(problems) => {
                let mut lines = Vec::new();
                for problem in problems {
                    let reason = one_line(problem.reason.as_str());
                    lines.push(format!("{}: {reason}", problem.field));
                    let target = match problem.field.as_str() {
                        PREFIX | URL | REF | FILE | CREDENTIALS => {
                            Some((0, problem.field.as_str()))
                        }
                        other => other
                            .strip_prefix("local_files.")
                            .and_then(|rest| rest.split_once('.'))
                            .and_then(|(component, slot)| self.slot_row(component, slot))
                            .map(|index| (index, PATH)),
                    };
                    if let Some((index, name)) = target {
                        self.chooser.set_field_error(index, name, reason);
                    }
                }
                lines.join("\n")
            }
            Error::Changed => "catalog-sets.yaml changed on the disk after this editor opened. \
                               Nothing was saved, and what you typed stays. Press Esc and open \
                               the editor again."
                .to_string(),
            other => one_line(&other.to_string()),
        };
        self.report = said.clone();
        said
    }

    fn slot_row(&self, component: &str, slot: &str) -> Option<usize> {
        self.rows.iter().position(
            |row| matches!(row, Row::Slot { component: c, slot: s } if c == component && s == slot),
        )
    }

    fn secret_stored(&mut self, runtime: SecretRuntime, name: &str, view: Option<&SecretsView>) {
        if let Some(read) = &mut self.read {
            let mut preview = read.preview.clone();
            if let Some(view) = view {
                preview = preview.with_state(view);
            }
            for secret in &mut preview.secrets {
                if secret.runtime == runtime && secret.name.as_str() == name {
                    secret.has_value = Some(true);
                }
            }
            read.preview = preview;
        }
        let row = self.rows.iter().position(
            |row| matches!(row, Row::Secret { runtime: r, name: n } if *r == runtime && n == name),
        );
        if let Some(index) = row {
            self.chooser.clear_field_of(index, VALUE);
        }
        self.report = format!(
            "Secret {name} is stored in the instance. Its value is in no file of this computer."
        );
        self.rebuild();
    }

    /// The keys go back to the list, on the same row, and the next entry into
    /// its fields starts at the first field. What was typed stays.
    fn back_to_list(&mut self) {
        let selected = self.chooser.selected();
        self.chooser.select(selected);
    }

    pub(super) fn on_mouse(&mut self, mouse: ListMouse, column: u16, row: u16) {
        if self.ask.is_none() {
            self.chooser.on_mouse(mouse, column, row);
        }
    }
}

fn slot_item(slot: &narsor_catalog_client::SlotView, stale: bool) -> ChooserItem {
    let need = if slot.optional {
        "optional: it can stay empty"
    } else {
        "required: the approval needs a file"
    };
    let mut description = format!(
        "Part 2 of 3. A linked file of {} ({need}). It goes to {} in the image. Give the path of \
         a file on this computer. Only the path is saved, never the file.",
        slot.component, slot.target
    );
    if let Some(problem) = &slot.problem {
        description.push_str(&format!("\nProblem: {problem}"));
    }
    if stale {
        description.push_str("\nThis row is from an earlier read.");
    }
    ChooserItem::new(
        format!("slot {}.{}", slot.component, slot.slot),
        description,
    )
    .with_field(
        ChooserField::text(PATH)
            .described("a path on this computer; empty: no file")
            .with_value(
                slot.path
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            ),
    )
}

fn secret_item(secret: &narsor_catalog_client::SetSecret, stale: bool) -> ChooserItem {
    let state = match secret.has_value {
        Some(true) => "has a value",
        Some(false) => "no value",
        None => "unknown: the instance did not tell",
    };
    let mut description = format!(
        "Part 3 of 3. The secret {} for the {}. State: {state}. Used by: {}. Enter on the field \
         sends the value to the instance; it is in no file of this computer, and the field is \
         empty after it was stored. A value that is stored stays until you remove it with \
         `narsor-cli secret remove`.",
        secret.name,
        secret.runtime.as_str(),
        secret
            .items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
    );
    if stale {
        description.push_str("\nThis row is from an earlier read.");
    }
    ChooserItem::new(format!("secret {}", secret.name), description).with_field(
        ChooserField::secret(VALUE)
            .required()
            .limited(MAX_SECRET_VALUE_BYTES)
            .described("the value; it is drawn as dots"),
    )
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    fn set_editor_mut(&mut self) -> Option<&mut SetEditor> {
        self.catalogue_dialog_mut()?.editor.as_deref_mut()
    }

    /// The open editor, if it is the one that started a job.
    fn editor_of(&mut self, seq: u64) -> Option<&mut SetEditor> {
        self.set_editor_mut().filter(|editor| editor.seq == seq)
    }

    /// `E`: opens the editor for the selected set, or says why not.
    pub(super) fn edit_selected_set(&mut self) {
        let choice = self
            .catalogue_dialog()
            .and_then(|dialog| dialog.selected_source_choice());
        let why = match &choice {
            Some(Choice::Set(prefix)) => {
                let is_registered = self.catalogue.as_ref().is_none_or(|catalogue| {
                    let mut sources = catalogue.sources().iter();
                    sources
                        .find(|source| Some(&source.choice) == choice.as_ref())
                        .is_none_or(|source| source.is_registered)
                });
                if is_registered {
                    self.open_set_editor(Some(prefix.clone()));
                    return;
                }
                format!(
                    "edit: {prefix} is no longer in catalog-sets.yaml, so there is nothing to \
                     edit (an approval removes it)"
                )
            }
            Some(Choice::Own) => "edit: local is your own catalogue, not a set in \
                                  catalog-sets.yaml; select a catalog set"
                .to_string(),
            _ => "edit: select a catalog set in the Sets panel".to_string(),
        };
        self.notify(Severity::Warning, why);
    }

    /// Opens the editor for the set `prefix`, or for a new set.
    pub(super) fn open_set_editor(&mut self, prefix: Option<String>) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        let started = self
            .background
            .start(key(CatalogueJob::SetEditor), async move {
                let opened = client.open_set(prefix.as_deref()).await;
                Outcome::new(move |app: &mut TaskApp| app.on_set_opened(opened))
            });
        self.tell_busy(started);
    }

    fn on_set_opened(&mut self, opened: Result<OpenedSet, Error>) {
        match opened {
            Ok(opened) => {
                let Some(catalogue) = &mut self.catalogue else {
                    return;
                };
                catalogue.editor_seq += 1;
                let seq = catalogue.editor_seq;
                if let Some(dialog) = self.catalogue_dialog_mut() {
                    dialog.editor = Some(Box::new(SetEditor::new(seq, opened)));
                }
            }
            Err(error) => self.notify(
                Severity::Error,
                format!("set editor: {}", one_line(&error.to_string())),
            ),
        }
        self.sync_catalogue_dialog();
    }

    /// A paste while the view has the keys: into the field being typed in.
    pub(super) fn on_catalogue_paste(&mut self, pasted: &str) {
        if let Some(editor) = self.set_editor_mut().filter(|editor| editor.ask.is_none()) {
            editor.chooser.paste(pasted);
            editor.sync();
        }
    }

    /// A key while the editor is open.
    pub(super) fn on_set_editor_key(&mut self, pressed: KeyEvent) -> Request {
        let Some(editor) = self.set_editor_mut() else {
            return Request::None;
        };
        if editor.ask.is_some() {
            self.on_set_question_key(&pressed);
            return Request::None;
        }
        if !editor.chooser.is_typing() {
            match keymap::lookup(Context::Panel, &pressed) {
                Some(Action::Help) => {
                    self.help_open = true;
                    return Request::None;
                }
                Some(Action::Quit) => {
                    self.on_quit();
                    return Request::None;
                }
                _ => {}
            }
        }
        // `Esc` in a field returns to the list; on the list it closes the editor.
        if pressed.code == KeyCode::Esc
            && editor.chooser.fields_focused()
            && !editor.chooser.is_confirming()
        {
            editor.back_to_list();
            return Request::None;
        }
        match editor.chooser.on_key(pressed) {
            ChooserAction::None | ChooserAction::Cleared => {}
            ChooserAction::Cancel => {
                // What was typed is not kept, and nothing was written.
                if let Some(dialog) = self.catalogue_dialog_mut() {
                    dialog.editor = None;
                }
                self.sync_catalogue_dialog();
                return Request::None;
            }
            ChooserAction::Blocked(reason) => {
                self.notify(Severity::Warning, one_line(&reason));
            }
            ChooserAction::Submit(submission) => self.on_set_editor_submit(submission.index),
        }
        if let Some(editor) = self.set_editor_mut() {
            editor.sync();
        }
        Request::None
    }

    fn on_set_question_key(&mut self, pressed: &KeyEvent) {
        let Some(action) = keymap::lookup(Context::CatalogueConfirm, pressed) else {
            return;
        };
        match action {
            Action::Help => self.help_open = true,
            Action::Quit => self.on_quit(),
            Action::Accept => self.on_set_fetch_agreed(),
            Action::Cancel => {
                if let Some(editor) = self.set_editor_mut() {
                    editor.ask = None;
                    editor.text = LongText::default();
                    editor.report = "The fetch was not agreed: nothing was fetched.".to_string();
                }
            }
            other => {
                if let Some(editor) = self.set_editor_mut() {
                    editor.text.on_action(other);
                }
            }
        }
    }

    fn on_set_editor_submit(&mut self, index: usize) {
        let Some(editor) = self.set_editor_mut() else {
            return;
        };
        match editor.rows.get(index) {
            Some(Row::Set | Row::Read) => {
                let form = editor.form();
                self.start_set_read(form, None);
            }
            Some(Row::Slot { .. }) => editor.back_to_list(),
            Some(Row::Secret { .. }) => self.start_secret_write(index),
            Some(Row::Save) => self.start_set_save(),
            None => {}
        }
    }

    /// `y`: the owner agrees to the fetch, and the read goes on.
    fn on_set_fetch_agreed(&mut self) {
        let Some(editor) = self.set_editor_mut() else {
            return;
        };
        let Some(ask) = editor.ask.take() else {
            return;
        };
        editor.text = LongText::default();
        self.start_set_read(ask.form, Some(ask.id));
    }

    /// Reads the set file of `form`. `agreed`: the consent that the owner
    /// gave just now, recorded before the read.
    fn start_set_read(&mut self, form: SetForm, agreed: Option<ConsentId>) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        let api = self.client.clone();
        let Some(editor) = self.set_editor_mut() else {
            return;
        };
        let (seq, is_new) = (editor.seq, editor.is_new);
        editor.report = "Reading the set file…".to_string();
        let started = self
            .background
            .start(key(CatalogueJob::SetEditor), async move {
                let answer = async {
                    if let Some(id) = &agreed {
                        client.agree_fetch(&form, id).await?;
                    }
                    match client.read_set(&form, is_new, Prompts::Never).await? {
                        SetRead::Read(preview) => Ok(SetRead::Read(
                            // Without the state of the instance a row says
                            // "unknown".
                            match api.control_secrets().await {
                                Ok(view) => preview.with_state(&view),
                                Err(_) => preview,
                            },
                        )),
                        waiting => Ok(waiting),
                    }
                }
                .await;
                Outcome::new(move |app: &mut TaskApp| app.on_set_read(seq, form, answer))
            });
        self.tell_busy(started);
    }

    fn on_set_read(&mut self, seq: u64, form: SetForm, answer: Result<SetRead, Error>) {
        let Some(editor) = self.editor_of(seq) else {
            return;
        };
        match answer {
            Ok(SetRead::Read(preview)) => editor.accept_read(&form, preview),
            Ok(SetRead::Waiting(waiting)) => {
                editor.report = "Git needs your consent before it fetches the repository.".into();
                editor.ask_consent(form, &waiting);
            }
            Err(error) => {
                let said = editor.refuse(&error);
                self.notify(Severity::Error, format!("set editor: {}", one_line(&said)));
            }
        }
    }

    fn start_set_save(&mut self) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        let Some(editor) = self.set_editor_mut() else {
            return;
        };
        let (seq, is_new, stamp, form) = (
            editor.seq,
            editor.is_new,
            editor.stamp.clone(),
            editor.form(),
        );
        let started = self
            .background
            .start(key(CatalogueJob::SetEditor), async move {
                let saved = client.save_set(&form, is_new, &stamp).await;
                Outcome::new(move |app: &mut TaskApp| app.on_set_saved(seq, saved))
            });
        self.tell_busy(started);
    }

    /// The answer of a save. The file is written also when the owner closed
    /// the editor while the save ran, so a saved set is told and read again
    /// with or without the editor.
    fn on_set_saved(&mut self, seq: u64, saved: Result<narsor_catalog_client::SavedSet, Error>) {
        let saved = match saved {
            Ok(saved) => saved,
            Err(error) => {
                // A refusal wrote nothing: it is for the editor that asked.
                if let Some(editor) = self.editor_of(seq) {
                    let said = editor.refuse(&error);
                    self.notify(Severity::Error, format!("set editor: {}", one_line(&said)));
                }
                return;
            }
        };
        let is_open = self.editor_of(seq).is_some();
        let prefix = saved.prefix.to_string();
        let mut report = format!(
            "Saved the set {prefix} in catalog-sets.yaml. It is not approved: use Check and \
             Approve below."
        );
        for warning in &saved.warnings {
            report.push_str(&format!("\nWarning: {warning}"));
        }
        if let Some(dialog) = self.catalogue_dialog_mut() {
            if is_open {
                dialog.editor = None;
            }
            dialog.move_focus(super::catalogue::CatalogueFocus::Actions);
        }
        self.limit_actions(Some(Choice::Set(prefix.clone())));
        self.report_catalogue(report);
        self.notify(
            Severity::Success,
            format!("catalog set {prefix} is saved: check it and approve it in Actions"),
        );
        self.reread_catalogue();
    }

    /// Sends the value of the secret of row `index` to the instance.
    fn start_secret_write(&mut self, index: usize) {
        let api = self.client.clone();
        let Some(editor) = self.set_editor_mut() else {
            return;
        };
        let Some(Row::Secret { runtime, name }) = editor.rows.get(index).cloned() else {
            return;
        };
        let value = SecretValue::new(editor.typed(index, VALUE));
        let seq = editor.seq;
        editor.report = format!("Sending the value of {name}…");
        let started = self
            .background
            .start(key(CatalogueJob::SetSecret), async move {
                let stored = api.control_set_secret(runtime, &name, &value).await;
                let view = match &stored {
                    Ok(_) => api.control_secrets().await.ok(),
                    Err(_) => None,
                };
                Outcome::new(move |app: &mut TaskApp| {
                    app.on_secret_stored(seq, runtime, &name, stored.map(|_| ()), view);
                })
            });
        self.tell_busy(started);
    }

    fn on_secret_stored(
        &mut self,
        seq: u64,
        runtime: SecretRuntime,
        name: &str,
        stored: Result<(), ClientError>,
        view: Option<SecretsView>,
    ) {
        let Some(editor) = self.editor_of(seq) else {
            return;
        };
        match stored {
            Ok(()) => {
                editor.secret_stored(runtime, name, view.as_ref());
                self.notify(Severity::Success, format!("secret {name} is stored"));
            }
            Err(error) => {
                // The refusal of a store names the commands that store the
                // key by hand, one to a line; it never holds the value.
                let message = match &error {
                    ClientError::Refused { message, .. } | ClientError::Request { message, .. } => {
                        message.lines().map(one_line).collect::<Vec<_>>().join("\n")
                    }
                    other => failure_reason(other),
                };
                editor.report = format!("Secret {name} was not stored: {message}");
                self.notify(
                    Severity::Error,
                    format!("secret {name} was not stored: {}", failure_reason(&error)),
                );
            }
        }
    }
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// Draws the editor over `area`: the report of the last step above the list,
/// its description and its fields; while the fetch asks for a consent, the
/// complete text that the consent covers with the question and its keys under
/// it. `loading`: the marker of a job that runs.
pub(super) fn render(
    frame: &mut Frame,
    area: Rect,
    editor: &mut SetEditor,
    loading: Option<&str>,
    styles: &Styles,
) {
    let mut title = format!(" {}", editor.title());
    if editor.read.is_some() && editor.is_stale() {
        title.push_str(" · read the set file again");
    }
    if let Some(loading) = loading {
        title.push_str(&format!(" {loading}"));
    }
    title.push(' ');
    let block = styles.padded(styles.panel(title, true));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width).max(1);

    if let Some(ask) = &editor.ask {
        let question: Vec<Line> = wrap(&ask.question, width)
            .into_iter()
            .map(|row| Line::styled(row, styles.strong(Role::Attention)))
            .collect();
        let rows = u16::try_from(question.len() + 1).unwrap_or(u16::MAX);
        let [text_area, ask_area] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(rows.min(inner.height)),
        ])
        .areas(inner);
        editor
            .text
            .fit(usize::from(text_area.width), usize::from(text_area.height));
        let first = editor.text.scroll.offset();
        let shown: Vec<Line> = editor
            .text
            .rows
            .iter()
            .skip(first)
            .take(usize::from(text_area.height))
            .map(|row| Line::styled(row.clone(), styles.of(Role::Calm)))
            .collect();
        frame.render_widget(Paragraph::new(shown), text_area);
        let options = Rect::new(
            ask_area.x,
            ask_area.y + ask_area.height.saturating_sub(1),
            ask_area.width,
            1,
        );
        let asked = Rect {
            height: ask_area.height.saturating_sub(1),
            ..ask_area
        };
        frame.render_widget(Paragraph::new(question), asked);
        frame.render_widget(
            Paragraph::new(keymap::modal_hint_line(
                Context::CatalogueConfirm,
                styles,
                width,
            )),
            options,
        );
        editor.chooser.forget_drawn();
        return;
    }

    let mut report: Vec<Line> = editor
        .report
        .lines()
        .flat_map(|line| wrap(line, width))
        .map(|row| Line::styled(row, styles.of(Role::Attention)))
        .collect();
    report.truncate(REPORT_ROWS);
    let rows = u16::try_from(report.len()).unwrap_or(0);
    let [header, body] = Layout::vertical([
        Constraint::Length(rows.min(inner.height)),
        Constraint::Min(3),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(report), header);
    chooser::render(frame, body, &mut editor.chooser, styles, true);
}
