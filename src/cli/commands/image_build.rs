//! `image build --push <registry-prefix>`: builds the task image of
//! `runtime.yaml` for a backend that runs images, on the user's own
//! computer or in CI, pushes it with the user's own `docker login`, and
//! records it in `runtime.yaml` as `task_image.built`.
//!
//! The build is the one the local controller's Docker mode runs
//! ([`narsor_docker::task_image`]); only the tag, the labels and the push
//! differ. The images it builds carry no controller label, so the local
//! controller's garbage collection never removes them.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use narsor_docker::docker::{DockerCli, DockerTransport, UserIds};
use narsor_docker::task_image::{self, BUILT_AT_LABEL, MANAGED_LABEL};
use narsor_model::domain::runtime_catalog::{BuiltTaskImage, RuntimeCatalog};
use narsor_model::domain::ImageReference;
use narsor_shared::catalog_paths::CatalogPaths;
use sha2::{Digest as _, Sha256};

use super::{CliError, Result};

/// The repository name below the registry prefix.
const IMAGE_NAME: &str = "narsor-task-image";
/// The label with the fingerprint of the definition the image was built from.
const FINGERPRINT_LABEL: &str = "io.narsor.fingerprint";
/// How long one `version` script may run, as in the local controller.
const VERSION_TIMEOUT: Duration = Duration::from_secs(60);
/// How much of a `version` script's output is kept, as in the local controller.
const VERSION_OUTPUT_CAP: usize = 1024;

/// `narsor-cli image build`.
#[derive(Debug, Clone, Args)]
pub struct ImageBuildArgs {
    /// Where to push the image: a registry and path, for example
    /// `registry.example/team`. The image is pushed as
    /// `REGISTRY_PREFIX/narsor-task-image:<tag>`.
    #[arg(long, value_name = "REGISTRY_PREFIX")]
    pub push: String,
    /// The runtime.yaml to build (default: `{catalog}/runtime/runtime.yaml`).
    #[arg(long, value_name = "FILE")]
    pub runtime: Option<PathBuf>,
    /// The user the task runs as on the backend, `UID:GID`; the image gets a
    /// passwd and group entry for it.
    #[arg(long, value_name = "UID:GID", default_value = "1000:1000")]
    pub user: String,
}

/// `narsor-cli image build` with the `docker` CLI.
pub fn image_build(catalog: &Path, args: &ImageBuildArgs) -> Result<()> {
    image_build_with(&DockerCli::default(), catalog, args, &std::env::temp_dir()).map(drop)
}

/// `narsor-cli image build` with `docker`; the build context is a fresh
/// directory below `context_parent`.
pub fn image_build_with(
    docker: &dyn DockerTransport,
    catalog: &Path,
    args: &ImageBuildArgs,
    context_parent: &Path,
) -> Result<BuiltTaskImage> {
    image_build_reporting(
        docker,
        catalog,
        args,
        context_parent,
        &mut std::io::stderr(),
    )
}

/// [`image_build_with`], its warnings written to `warnings`.
pub fn image_build_reporting(
    docker: &dyn DockerTransport,
    catalog: &Path,
    args: &ImageBuildArgs,
    context_parent: &Path,
    warnings: &mut dyn std::io::Write,
) -> Result<BuiltTaskImage> {
    let file = args
        .runtime
        .clone()
        .unwrap_or_else(|| catalog.join("runtime").join("runtime.yaml"));
    let text = read_runtime(catalog, &file)?;
    let runtime: RuntimeCatalog = serde_yaml::from_str(&text)
        .map_err(|error| CliError::usage(format!("{} cannot be read: {error}", file.display())))?;
    let problems = runtime.problems();
    if !problems.is_empty() {
        return Err(CliError::usage(format!(
            "{} is not usable:\n  {}",
            file.display(),
            problems.join("\n  ")
        )));
    }
    let definition = match &runtime.task_image {
        Some(definition) if !definition.components.is_empty() => definition,
        _ => {
            return Err(CliError::usage(format!(
                "nothing to build in {}: a task image without components runs its base; name \
                 the base by digest",
                file.display()
            )))
        }
    };
    for component in definition.components.iter().filter(|c| !c.home.is_empty()) {
        let _ = writeln!(
            warnings,
            "narsor-cli: warning: component '{}' copies host files into HOME ('home'); a \
             backend that runs images refuses it. The image is still usable by the local \
             controller.",
            component.name
        );
    }
    let user = parse_user(&args.user)?;
    let prefix = args.push.trim_end_matches('/');
    check_prefix(prefix)?;

    let script_dir = file.parent().unwrap_or(Path::new("."));
    let sets_dir = CatalogPaths::new(catalog).sets_dir();
    let sealed = definition
        .seal(script_dir, Some(&sets_dir))
        .map_err(|problems| {
            CliError::usage(format!(
                "{} is not usable:\n  {}",
                file.display(),
                problems.join("\n  ")
            ))
        })?;
    let fingerprint = definition.fingerprint();
    let versions = task_image::check_versions_reporting(
        &sealed,
        &BTreeMap::new(),
        VERSION_TIMEOUT,
        VERSION_OUTPUT_CAP,
        &mut |component, error, _| {
            let _ = writeln!(
                warnings,
                "narsor-cli: warning: the version script of component '{component}' {error}; \
                 the build goes on with an empty version"
            );
        },
    );
    let base = &sealed.base.reference;
    if let Err(error) = docker.pull_image(base) {
        let _ = writeln!(
            warnings,
            "narsor-cli: warning: cannot pull the base {base}, using a local copy: {error}"
        );
    }
    let base_id = docker
        .inspect_image(base)
        .ok()
        .flatten()
        .map(|info| info.id);
    let tag = format!(
        "{prefix}/{IMAGE_NAME}:{}-{}",
        &fingerprint[..12],
        &content_hash(base_id.as_deref(), &versions)[..12]
    );
    let labels = BTreeMap::from([
        (MANAGED_LABEL.to_string(), "true".to_string()),
        (FINGERPRINT_LABEL.to_string(), fingerprint.clone()),
        (BUILT_AT_LABEL.to_string(), chrono::Utc::now().to_rfc3339()),
    ]);
    let context = context_parent.join(format!(
        "narsor-image-build-{}",
        uuid::Uuid::new_v4().simple()
    ));
    task_image::build(
        docker,
        &context,
        &sealed,
        user,
        &versions,
        tag.clone(),
        labels,
    )
    .map_err(|failure| CliError::failure(failure.message))?;
    println!("Built {tag}");

    let image = docker.push_image(&tag).map_err(|error| {
        CliError::failure(format!(
            "cannot push {tag} to {prefix}: {error}\nLog in to the registry with `docker login \
             {}` and run the build again; runtime.yaml is unchanged.",
            registry_of(prefix)
        ))
    })?;
    let built = BuiltTaskImage { image, fingerprint };
    let updated = record_built(&text, &built).map_err(CliError::failure)?;
    write_replacing(&file, &updated).map_err(|error| {
        CliError::failure(format!(
            "pushed {}, but cannot write {}: {error}. Add this line under task_image by \
             hand:\n  {}",
            built.image,
            file.display(),
            built_line(&built)
        ))
    })?;
    println!("Pushed {}", built.image);
    println!(
        "Recorded it in {} as task_image.built. Next: copy runtime.yaml to the catalogue of the \
         control plane (on Kubernetes the `runtime.yaml` key of the catalogue ConfigMap) and make \
         sure the cluster's admission policy admits images from its registry.",
        file.display()
    );
    Ok(built)
}

fn read_runtime(catalog: &Path, file: &Path) -> Result<String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if catalog.join("runtime.yaml").is_file() {
                Err(CliError::usage(format!(
                    "{} does not exist, but {} does: the runtime catalogue moved to \
                     {{catalog}}/runtime/ (see docs/user/local-docker.md)",
                    file.display(),
                    catalog.join("runtime.yaml").display()
                )))
            } else {
                Err(CliError::usage(format!(
                    "{} does not exist: define task_image in it (see \
                     docs/user/local-docker.md)",
                    file.display()
                )))
            }
        }
        Err(error) => Err(CliError::failure(format!(
            "cannot read {}: {error}",
            file.display()
        ))),
    }
}

fn parse_user(user: &str) -> Result<UserIds> {
    let parsed = user
        .split_once(':')
        .and_then(|(uid, gid)| Some((uid.parse().ok()?, gid.parse().ok()?)));
    match parsed {
        Some((uid, gid)) => Ok(UserIds { uid, gid }),
        None => Err(CliError::usage(format!(
            "--user {user:?} is not UID:GID, for example 1000:1000"
        ))),
    }
}

/// Refuses a prefix that does not make an image reference with the tag.
fn check_prefix(prefix: &str) -> Result<()> {
    let probe = format!("{prefix}/{IMAGE_NAME}:probe");
    match ImageReference::parse(&probe) {
        Ok(_) if !prefix.is_empty() && prefix == prefix.to_lowercase() => Ok(()),
        Ok(_) => Err(CliError::usage(format!(
            "--push {prefix:?} must be a lower-case registry and path, for example \
             registry.example/team"
        ))),
        Err(error) => Err(CliError::usage(format!(
            "--push {prefix:?} is not a registry prefix: {error}"
        ))),
    }
}

/// The registry of `prefix`, for `docker login`: its first part when that
/// names a host (a `.` or a `:`, or `localhost`), else Docker Hub.
fn registry_of(prefix: &str) -> &str {
    let first = prefix.split('/').next().unwrap_or(prefix);
    if prefix.contains('/') && (first.contains('.') || first.contains(':') || first == "localhost")
    {
        first
    } else {
        "docker.io"
    }
}

/// The sha256 (hex) over the base image id and the version outputs.
fn content_hash(base_id: Option<&str>, versions: &BTreeMap<String, String>) -> String {
    let mut content = Sha256::new();
    content.update(base_id.unwrap_or_default());
    for (name, output) in versions {
        content.update([0]);
        content.update(name);
        content.update([0]);
        content.update(output);
    }
    content
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn built_line(built: &BuiltTaskImage) -> String {
    format!(
        "built: {{ image: \"{}\", fingerprint: \"{}\" }}",
        built.image, built.fingerprint
    )
}

/// Writes `text` to a temporary file beside `file`, then renames it over
/// `file`, so a reader never sees half a file.
fn write_replacing(file: &Path, text: &str) -> std::io::Result<()> {
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = file.with_file_name(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut out = fs::File::create(&temporary)?;
        if let Ok(metadata) = fs::metadata(file) {
            out.set_permissions(metadata.permissions())?;
        }
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        fs::rename(&temporary, file)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// `text` (a `runtime.yaml`) with `task_image.built` set to `built`, by a
/// text edit that keeps every comment and every other value: an existing
/// `built:` child of `task_image:` (and its deeper lines) is replaced, or a
/// new line is added right below `task_image:`. Refused, with the line to
/// add by hand, when `task_image` is not a block mapping or the edit would
/// change anything else.
pub fn record_built(text: &str, built: &BuiltTaskImage) -> std::result::Result<String, String> {
    let by_hand = |reason: &str| {
        format!(
            "{reason}; add this line under task_image in runtime.yaml by hand:\n  {}",
            built_line(built)
        )
    };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let indent_of = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let is_content = |line: &str| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with('#')
    };
    let Some(header) = lines.iter().position(|line| {
        line.starts_with("task_image:") && {
            let rest = line["task_image:".len()..].trim();
            rest.is_empty() || rest.starts_with('#') || rest.starts_with('{')
        }
    }) else {
        return Err(by_hand("runtime.yaml has no top-level 'task_image:' line"));
    };
    if lines[header]["task_image:".len()..].trim().starts_with('{') {
        return Err(by_hand("task_image is written as a flow mapping ('{ … }')"));
    }
    let child_indent = lines[header + 1..]
        .iter()
        .find(|line| is_content(line))
        .map(|line| indent_of(line))
        .filter(|indent| *indent > 0)
        .unwrap_or(2);
    let new_line = format!("{}{}\n", " ".repeat(child_indent), built_line(built));

    // The block of task_image: every line up to the first content line
    // indented less than its children.
    let block_end = lines[header + 1..]
        .iter()
        .position(|line| is_content(line) && indent_of(line) < child_indent)
        .map_or(lines.len(), |offset| header + 1 + offset);
    let existing = (header + 1..block_end).find(|&index| {
        let line = lines[index];
        is_content(line)
            && indent_of(line) == child_indent
            && line.trim_start().starts_with("built:")
    });
    let mut out: Vec<&str> = Vec::with_capacity(lines.len() + 1);
    match existing {
        Some(start) => {
            let end = (start + 1..block_end)
                .find(|&index| {
                    let line = lines[index];
                    line.trim().is_empty() || indent_of(line) <= child_indent
                })
                .unwrap_or(block_end);
            out.extend(&lines[..start]);
            out.push(&new_line);
            out.extend(&lines[end..]);
        }
        None => {
            out.extend(&lines[..=header]);
            if !lines[header].ends_with('\n') {
                out.push("\n");
            }
            out.push(&new_line);
            out.extend(&lines[header + 1..]);
        }
    }
    let updated = out.concat();

    let parse = |text: &str| serde_yaml::from_str::<RuntimeCatalog>(text).ok();
    let (Some(mut old), Some(mut new)) = (parse(text), parse(&updated)) else {
        return Err(by_hand("the edited runtime.yaml does not parse"));
    };
    let recorded = new
        .task_image
        .as_mut()
        .and_then(|task_image| task_image.built.take());
    if let Some(task_image) = old.task_image.as_mut() {
        task_image.built = None;
    }
    if recorded.as_ref() != Some(built) || old != new {
        return Err(by_hand("the edit would change more than task_image.built"));
    }
    Ok(updated)
}
