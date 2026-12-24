//! The files of a catalogue in memory, and a complete version of one.
//!
//! A catalogue has at most [`MAX_CATALOGUE_BYTES`], and the comparison needs
//! four of them at the same time (the folder, the sets, the active version
//! and the base), so plain maps are enough and make every rule testable
//! without a disk.
//!
//! [`MAX_CATALOGUE_BYTES`]: narsor_protocol::controller::MAX_CATALOGUE_BYTES

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::Arc;

use narsor_catalog::digest::sha256_hex;
use narsor_catalog::layout::{place_of, CatalogSource};
use narsor_catalog::manifest::version_id;
use narsor_protocol::controller::{
    CatalogueFileBytes, CatalogueManifest, CatalogueVersionId, CatalogueVersionResponse,
};
use narsor_shared::catalog_paths::SETS_DIR;
use serde::{Deserialize, Serialize};

/// One file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileEntry {
    pub bytes: Bytes,
    /// Whether the owner may execute it.
    pub executable: bool,
}

impl FileEntry {
    pub fn new(bytes: Vec<u8>, executable: bool) -> Self {
        Self {
            bytes: Bytes(bytes.into()),
            executable,
        }
    }

    pub fn sha256(&self) -> String {
        sha256_hex(&self.bytes.0)
    }
}

/// Shared bytes, base64 in a state file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CatalogueFileBytes", into = "CatalogueFileBytes")]
pub(crate) struct Bytes(pub Arc<[u8]>);

impl From<CatalogueFileBytes> for Bytes {
    fn from(bytes: CatalogueFileBytes) -> Self {
        Self(bytes.0.into())
    }
}

impl From<Bytes> for CatalogueFileBytes {
    fn from(bytes: Bytes) -> Self {
        Self(bytes.0.to_vec())
    }
}

/// Files by their path relative to the catalogue.
pub(crate) type Files = BTreeMap<String, FileEntry>;

/// The files of `source` in `files`.
pub(crate) fn of_source<'a>(
    files: &'a Files,
    source: &'a CatalogSource,
) -> impl Iterator<Item = (&'a String, &'a FileEntry)> {
    files
        .iter()
        .filter(move |(path, _)| CatalogSource::of(path) == *source)
}

/// The files of one directory that Narsor itself wrote, as paths that start
/// with `prefix`. A link or a special file is an error.
pub(crate) fn read_tree(dir: &Path, prefix: &str) -> io::Result<Files> {
    let mut files = Files::new();
    let mut pending = vec![(dir.to_path_buf(), prefix.to_string())];
    while let Some((folder, shown)) = pending.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("a file name is not UTF-8"))?;
            let path = format!("{shown}/{name}");
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                pending.push((entry.path(), path));
            } else if metadata.is_file() {
                let executable = metadata.permissions().mode() & 0o100 != 0;
                files.insert(
                    path,
                    FileEntry::new(std::fs::read(entry.path())?, executable),
                );
            } else {
                return Err(io::Error::other(format!("'{path}' is not a plain file")));
            }
        }
    }
    Ok(files)
}

/// Writes `files` below the new, private directory `dir`. The paths must be
/// relative and inside ([`narsor_model::domain::runtime_catalog::is_relative_inside`]).
pub(crate) fn write_tree(dir: &Path, files: &Files) -> io::Result<()> {
    let make = |path: &Path| DirBuilder::new().recursive(true).mode(0o700).create(path);
    make(dir)?;
    for (path, file) in files {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            make(parent)?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if file.executable { 0o700 } else { 0o600 })
            .open(target)?
            .write_all(&file.bytes.0)?;
    }
    Ok(())
}

/// A version of the server with its files, checked.
#[derive(Clone)]
pub(crate) struct Version {
    pub id: CatalogueVersionId,
    pub manifest: CatalogueManifest,
    pub files: Files,
}

impl Version {
    /// Checks what the server sent for `expected`. The server is not trusted
    /// here: a file must have the hash of the manifest, the manifest the
    /// digest of the version, and every path must be one of a catalogue, as
    /// it can be written to the owner's disk.
    pub fn checked(
        expected: &CatalogueVersionId,
        response: CatalogueVersionResponse,
    ) -> Result<Self, String> {
        let CatalogueVersionResponse {
            id: _,
            manifest,
            files,
        } = response;
        if version_id(&manifest) != *expected {
            return Err(format!("the server sent another catalogue than {expected}"));
        }
        let listed = &manifest.content.files;
        if files.len() != listed.len() {
            return Err("the files of the version are not those of its manifest".to_string());
        }
        let mut checked = Files::new();
        for (path, bytes) in files {
            place_of(&path)
                .map_err(|problem| format!("the path '{path}' is refused: {problem}"))?;
            let file = listed
                .get(&path)
                .ok_or_else(|| format!("the manifest of the version does not list '{path}'"))?;
            let entry = FileEntry::new(bytes.0, file.executable);
            if entry.sha256() != file.sha256 {
                return Err(format!(
                    "the file '{path}' has another hash than its manifest"
                ));
            }
            checked.insert(path, entry);
        }
        Ok(Self {
            id: expected.clone(),
            manifest,
            files: checked,
        })
    }
}

/// `sets/<prefix>`, the folder of a set copy.
pub(crate) fn set_dir(prefix: &str) -> String {
    format!("{SETS_DIR}/{prefix}")
}
