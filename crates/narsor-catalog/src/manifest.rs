//! The content of a catalogue version, read from its directory, and the
//! digests that name it.
//!
//! The client makes the content of the directory it staged; the server makes
//! it again from the files it received and compares. Both use
//! [`content_of`], so that what was approved is what becomes active.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use narsor_protocol::controller::{
    CatalogueContent, CatalogueFile, CatalogueManifest, CatalogueSetOrigin, CatalogueVersionId,
};
use narsor_shared::catalog_paths::SETS_DIR;

use crate::digest::sha256_hex;
use crate::domain::canonical_sha256;
use crate::persistence::{read_json, PersistenceError};
use crate::sets::store::SET_META_FILE;
use crate::sets::SetMeta;

/// The files and the sets of the catalogue in `dir`, without images. It says
/// nothing about whether they are valid ([`crate::validate::validate`]); an
/// entry that is not a plain file or folder is an error.
pub fn content_of(dir: &Path) -> Result<CatalogueContent, PersistenceError> {
    let mut content = CatalogueContent::default();
    let mut pending = vec![String::new()];
    while let Some(folder) = pending.pop() {
        let path = dir.join(&folder);
        let at = |source| PersistenceError::io(&path, source);
        for entry in std::fs::read_dir(&path).map_err(at)? {
            let entry = entry.map_err(at)?;
            let path = entry.path();
            let at = |source| PersistenceError::io(&path, source);
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(at(io::Error::other("the name is not UTF-8")));
            };
            let relative = if folder.is_empty() {
                name.to_string()
            } else {
                format!("{folder}/{name}")
            };
            let metadata = entry.metadata().map_err(at)?;
            if metadata.is_dir() {
                pending.push(relative);
            } else if metadata.is_file() {
                let file = CatalogueFile {
                    sha256: sha256_hex(&std::fs::read(&path).map_err(at)?),
                    executable: metadata.permissions().mode() & 0o100 != 0,
                };
                content.files.insert(relative, file);
            } else {
                return Err(at(io::Error::other("it is a link or a special file")));
            }
        }
    }
    for prefix in set_copies(&content.files) {
        let meta: SetMeta = read_json(&dir.join(SETS_DIR).join(&prefix).join(SET_META_FILE))?;
        content.sets.insert(
            prefix,
            CatalogueSetOrigin {
                repository: meta.url,
                git_ref: meta.git_ref,
                commit: meta.commit,
            },
        );
    }
    Ok(content)
}

/// The prefixes below `sets/` that hold a file.
fn set_copies(files: &BTreeMap<String, CatalogueFile>) -> BTreeSet<String> {
    files
        .keys()
        .filter_map(|path| path.strip_prefix(SETS_DIR)?.strip_prefix('/'))
        .filter_map(|path| path.split_once('/'))
        .map(|(prefix, _)| prefix.to_string())
        .collect()
}

/// The digest that says whether two versions hold the same.
pub fn content_digest(content: &CatalogueContent) -> String {
    digest(content)
}

/// How `manifest` is named: its number and its digest.
pub fn version_id(manifest: &CatalogueManifest) -> CatalogueVersionId {
    CatalogueVersionId {
        number: manifest.number,
        manifest_digest: digest(manifest),
    }
}

fn digest(value: &impl serde::Serialize) -> String {
    let value = serde_json::to_value(value).expect("a manifest is always JSON");
    canonical_sha256(&value)
}
