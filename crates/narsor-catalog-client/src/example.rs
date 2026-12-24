//! The example catalogue for a folder that has none: the runtimes of tasks
//! and automations with their components (docs/user/local-docker.md).

use std::path::Path;

use narsor_shared::catalog_paths::{OLD_RUNTIME_FILES, RUNTIME_DIR};
use serde::Serialize;

use crate::error::Error;
use crate::files::FileEntry;
use crate::folder::{self, Change};
use crate::owner_folder::OwnerFolder;
use crate::shown::Shown;

/// The file of the runtime of tasks.
const RUNNER_FILE: &str = "runtime-runner.yaml";

/// The runtime files, by their name in the runtime directory.
const RUNTIMES: [(&str, &str); 2] = [
    (
        RUNNER_FILE,
        include_str!("../../../examples/catalog/runtime/runtime-runner.yaml"),
    ),
    (
        "runtime-automation.yaml",
        include_str!("../../../examples/catalog/runtime/runtime-automation.yaml"),
    ),
];

/// The files of the components, by their path in the runtime directory.
const COMPONENTS: &[(&str, &str)] = &[
    (
        "components/base-tools/component.yaml",
        include_str!("../../../examples/catalog/runtime/components/base-tools/component.yaml"),
    ),
    (
        "components/base-tools/install.sh",
        include_str!("../../../examples/catalog/runtime/components/base-tools/install.sh"),
    ),
    (
        "components/claude-code/component.yaml",
        include_str!("../../../examples/catalog/runtime/components/claude-code/component.yaml"),
    ),
    (
        "components/claude-code/install.sh",
        include_str!("../../../examples/catalog/runtime/components/claude-code/install.sh"),
    ),
    (
        "components/claude-code/version.sh",
        include_str!("../../../examples/catalog/runtime/components/claude-code/version.sh"),
    ),
    (
        "components/glab/component.yaml",
        include_str!("../../../examples/catalog/runtime/components/glab/component.yaml"),
    ),
    (
        "components/glab/install.sh",
        include_str!("../../../examples/catalog/runtime/components/glab/install.sh"),
    ),
    (
        "components/glab/version.sh",
        include_str!("../../../examples/catalog/runtime/components/glab/version.sh"),
    ),
];

/// The component that is written but not listed: it needs a token a new
/// installation does not have, and a task refuses to start without it.
const OPTIONAL_COMPONENT: &str = "  - glab\n";

/// What [`OwnerFolder::create_example`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExampleReport {
    pub folder: Shown,
    /// The complete path of the runtime file of tasks, or of the runtime file
    /// that the folder already has.
    pub runtime_file: Shown,
    /// The existing runtime file has the format of an older Narsor, which is
    /// not read any more.
    pub has_old_format: bool,
    /// The files that were written, by their path in the folder. Empty: the
    /// folder already has a runtime file, and nothing was written.
    pub written: Vec<Shown>,
    /// The files that were there before and stay as they are.
    pub kept: Vec<Shown>,
}

impl OwnerFolder {
    /// Writes the example into the folder, which is made when it does not
    /// exist. A folder with a runtime file gets nothing, and an existing file
    /// is never replaced.
    pub fn create_example(&self) -> Result<ExampleReport, Error> {
        let mut report = ExampleReport {
            folder: Shown::line(self.path.to_string_lossy()),
            runtime_file: self.shown(RUNNER_FILE),
            has_old_format: false,
            written: Vec::new(),
            kept: Vec::new(),
        };
        let names = OLD_RUNTIME_FILES
            .into_iter()
            .chain(RUNTIMES.iter().map(|(name, _)| *name));
        for name in names {
            if is_there(&self.path.join(RUNTIME_DIR).join(name))? {
                report.runtime_file = self.shown(name);
                report.has_old_format = OLD_RUNTIME_FILES.contains(&name);
                return Ok(report);
            }
        }
        let components = COMPONENTS
            .iter()
            .map(|(name, text)| (*name, (*text).to_string()));
        let runtimes = RUNTIMES.iter().map(|(name, text)| (*name, runtime(text)));
        let mut changes = Vec::new();
        // The runtimes last: with them the example is complete.
        for (name, text) in components.chain(runtimes) {
            let path = format!("{RUNTIME_DIR}/{name}");
            if is_there(&self.path.join(&path))? {
                report.kept.push(Shown::line(path));
                continue;
            }
            report.written.push(Shown::line(&path));
            changes.push(Change {
                path,
                before: None,
                after: Some(FileEntry::new(text.into_bytes(), false)),
            });
        }
        folder::apply(&self.path, &changes).map_err(Error::not_written)?;
        Ok(report)
    }

    fn shown(&self, runtime_file: &str) -> Shown {
        let path = self.path.join(RUNTIME_DIR).join(runtime_file);
        Shown::line(path.to_string_lossy())
    }
}

/// Whether something is at `path`, also a link that leads nowhere.
fn is_there(path: &Path) -> Result<bool, Error> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::disk(format!("{}: {error}", path.display()))),
    }
}

/// The runtime file for a new folder: without the component that needs a
/// token beyond that of Claude Code.
fn runtime(example: &str) -> String {
    example.replace(OPTIONAL_COMPONENT, "").replacen(
        ": copy this directory, with components/, to\n# {catalog}/runtime/.",
        ", written by Narsor from the example\n# catalogue.",
        1,
    )
}
