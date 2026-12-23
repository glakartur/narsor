//! A version that is being written: its files, not yet visible to anybody.

use std::collections::BTreeSet;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use narsor_catalog::layout::{place_of, CatalogSource};
use narsor_catalog::manifest::{content_digest, content_of};
use narsor_catalog::validate::{validate, ValidationProblem};
use narsor_engine::automations::AutomationCatalog;
use narsor_engine::controller_protocol::image_problems;
use narsor_engine::persistence::PersistenceError;
use narsor_protocol::controller::{CatalogueContent, CatalogueFile, RuntimeKind};
use narsor_shared::catalog_paths::{RUNTIME_DIR, SETS_DIR};

use super::store::CatalogueError;
use super::{DIR_MODE, EXECUTABLE_MODE, FILES_DIR, FILE_MODE};

/// The files of a commit as they arrive, in a directory of their own.
/// Dropping it removes them.
#[derive(Debug)]
pub struct StagedCatalogue {
    dir: PathBuf,
}

impl StagedCatalogue {
    /// An empty one below `staging`.
    pub(super) fn begin(staging: &Path) -> Result<Self, CatalogueError> {
        let staged = Self {
            dir: staging.join(uuid::Uuid::new_v4().simple().to_string()),
        };
        create_dir(&staged.files_dir())?;
        Ok(staged)
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the files are.
    pub(super) fn files_dir(&self) -> PathBuf {
        self.dir.join(FILES_DIR)
    }

    /// Adds the file `path`, relative to the catalogue. A path that is not
    /// one of a catalogue, or that was added before, is refused.
    pub fn add_file(
        &self,
        path: &str,
        bytes: &[u8],
        executable: bool,
    ) -> Result<(), CatalogueError> {
        let refuse = |reason: String| CatalogueError::Invalid(vec![problem_of(path, reason)]);
        place_of(path).map_err(refuse)?;
        let target = self.files_dir().join(path);
        let written = target
            .parent()
            .map_or(Ok(()), |parent| {
                DirBuilder::new()
                    .recursive(true)
                    .mode(DIR_MODE)
                    .create(parent)
            })
            .and_then(|()| {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(if executable {
                        EXECUTABLE_MODE
                    } else {
                        FILE_MODE
                    })
                    .open(&target)
            })
            .and_then(|mut file| file.write_all(bytes));
        written.map_err(|error| match error.kind() {
            // The path was added before, or a part of it is a file.
            ErrorKind::AlreadyExists | ErrorKind::NotADirectory => {
                refuse("another file has this path or a part of it".to_string())
            }
            _ => PersistenceError::io(&target, error).into(),
        })
    }

    /// Checks that the files are exactly those of `content`, that they are a
    /// valid catalogue, and that its images can run it. All problems come at
    /// once.
    pub fn verify(self, content: CatalogueContent) -> Result<VerifiedCatalogue, CatalogueError> {
        let files = self.files_dir();
        let mut problems = validate(&files);
        // Only a catalogue that is safe to read has a content.
        if problems.is_empty() {
            problems = self.differences(&content)?;
            problems.extend(problems_of_images(&files, &content));
        }
        if problems.is_empty() {
            Ok(VerifiedCatalogue {
                staged: self,
                content_digest: content_digest(&content),
                content,
            })
        } else {
            Err(CatalogueError::Invalid(problems))
        }
    }

    /// Where the files differ from what `content` says of them.
    pub(super) fn differences(
        &self,
        content: &CatalogueContent,
    ) -> Result<Vec<ValidationProblem>, CatalogueError> {
        let found = content_of(&self.files_dir())?;
        let mut problems: Vec<_> = content
            .files
            .keys()
            .chain(found.files.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|path| {
                let reason = difference(content.files.get(path), found.files.get(path))?;
                Some(problem_of(path, reason.to_string()))
            })
            .collect();
        problems.extend(
            content
                .sets
                .keys()
                .chain(found.sets.keys())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|prefix| content.sets.get(*prefix) != found.sets.get(*prefix))
                .map(|prefix| {
                    problem_of(
                        &format!("{SETS_DIR}/{prefix}"),
                        "the manifest names another origin than the copy of the set".to_string(),
                    )
                }),
        );
        Ok(problems)
    }
}

impl Drop for StagedCatalogue {
    fn drop(&mut self) {
        // After an activation the directory has moved away.
        match std::fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                tracing::warn!(dir = %self.dir.display(), %error, "catalogue: cannot remove a staged version; the next start does");
            }
            _ => {}
        }
    }
}

/// A staged version that may become active.
#[derive(Debug)]
pub struct VerifiedCatalogue {
    pub(super) staged: StagedCatalogue,
    pub(super) content: CatalogueContent,
    pub(super) content_digest: String,
}

/// Creates `dir` and the missing folders above it, for the server alone.
pub(super) fn create_dir(dir: &Path) -> Result<(), PersistenceError> {
    DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(dir)
        .map_err(|error| PersistenceError::io(dir, error))
}

/// How a file differs from its line in the manifest.
fn difference(
    listed: Option<&CatalogueFile>,
    found: Option<&CatalogueFile>,
) -> Option<&'static str> {
    match (listed, found) {
        (Some(listed), Some(found)) if listed.sha256 != found.sha256 => {
            Some("the file does not have the hash of the manifest")
        }
        (Some(listed), Some(found)) if listed.executable != found.executable => {
            Some("the executable bit is not that of the manifest")
        }
        (Some(_), None) => Some("the manifest lists the file, but it is missing"),
        (None, Some(_)) => Some("the manifest does not list the file"),
        _ => None,
    }
}

/// Why an image of `content` cannot be the one of its runtime.
fn problems_of_images(files: &Path, content: &CatalogueContent) -> Vec<ValidationProblem> {
    let mut problems = Vec::new();
    for (kind, record) in &content.images {
        let file = definition_file(*kind);
        if !content.files.contains_key(&file) {
            problems.push(problem_of(
                &file,
                format!("{} has an image but no definition", kind.definition_name()),
            ));
        }
        let of_record = image_problems(*kind, record, || {
            AutomationCatalog::new(files).fetch_secrets()
        });
        problems.extend(
            of_record
                .into_iter()
                .map(|reason| problem_of(&file, format!("the image record: {reason}"))),
        );
    }
    problems
}

/// The definition of the runtime `kind`, relative to the catalogue.
fn definition_file(kind: RuntimeKind) -> String {
    format!("{RUNTIME_DIR}/{}.yaml", kind.definition_name())
}

fn problem_of(file: &str, reason: String) -> ValidationProblem {
    ValidationProblem {
        file: file.to_string(),
        source: CatalogSource::of(file),
        item: place_of(file).ok().and_then(|place| place.item),
        reason,
    }
}
