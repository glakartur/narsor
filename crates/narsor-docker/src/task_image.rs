//! The task image build shared by the local controller's Docker mode and
//! `narsor-cli image build` (KTD12): the Dockerfile of a sealed
//! [`TaskImage`], its build context, the `version` scripts, and one build.
//!
//! The Dockerfile starts from the base, adds a passwd and group entry for
//! the user the task runs as, then one layer per component: its install
//! script, run with the component's `version` output as a build argument,
//! so a new version rebuilds that layer and the ones after it. The component
//! `narsor-cli` has no script: its layer is a copy of the program.
//!
//! [`check`] compares a definition with the published record (KTD9) and
//! [`published_record`] makes the record of a build.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use narsor_model::domain::{
    ComponentSecret, ImageReference, SecretDelivery, TaskImage, TaskImageComponent,
    NARSOR_CLI_COMPONENT,
};
use narsor_protocol::controller::{
    ImageUser, TaskImageBase, TaskImageComponentRecord, TaskImageHomeSource, TaskImageRecord,
    TaskImageReference, TaskImageSecret, TASK_IMAGE_RECORD_VERSION,
};
use narsor_shared::task_image_state::Finding;
use sha2::{Digest as _, Sha256};

use crate::docker::{
    kill_group, BuildRequest, DockerError, DockerResult, DockerTransport, ImageInfo, UserIds,
};

/// Builds `image` for `user` in the fresh directory `context` as `tag`,
/// with `versions` as the components' build arguments and `labels` on the
/// image; removes `context` when done. `narsor_cli` is the program of the
/// component [`NARSOR_CLI_COMPONENT`].
#[allow(clippy::too_many_arguments)]
pub fn build(
    docker: &dyn DockerTransport,
    context: &Path,
    image: &TaskImage,
    user: UserIds,
    versions: &BTreeMap<String, String>,
    tag: String,
    labels: BTreeMap<String, String>,
    narsor_cli: &Path,
) -> Result<ImageInfo, String> {
    let result = write_context(context, image, user, narsor_cli)
        .and_then(|()| build_in(docker, context, image, versions, tag, labels));
    let _ = fs::remove_dir_all(context);
    result
}

fn build_in(
    docker: &dyn DockerTransport,
    context: &Path,
    image: &TaskImage,
    versions: &BTreeMap<String, String>,
    tag: String,
    labels: BTreeMap<String, String>,
) -> Result<ImageInfo, String> {
    let request = BuildRequest {
        context: context.to_path_buf(),
        dockerfile: None,
        tag,
        build_args: build_args(&image.components, versions),
        labels,
    };
    docker
        .build_image(&request)
        .map_err(|error| build_failure(&image.components, &error))
}

/// The label every narsor-built image carries.
pub const MANAGED_LABEL: &str = "io.narsor.managed";

/// The label with the definition hash of the image.
pub const DEFINITION_LABEL: &str = "io.narsor.definition";

/// The label with the build time (RFC 3339).
pub const BUILT_AT_LABEL: &str = "io.narsor.built-at";

/// Where the component [`NARSOR_CLI_COMPONENT`] puts its program: a
/// directory every task and automation script has on its `PATH`.
const NARSOR_CLI_IN_IMAGE: &str = "/usr/local/bin/narsor-cli";

/// Where the component scripts are in the image.
pub const SCRIPTS_IN_IMAGE: &str = "/opt/narsor/components";

/// The user and group name of the added passwd and group entries.
pub const IMAGE_USER: &str = "narsor";

/// The environment variables a `version` script gets from the controller's
/// own environment; it gets nothing else.
pub const VERSION_SCRIPT_ENV: [&str; 3] = ["PATH", "HOME", "LANG"];

/// The failure of a build: the component whose layer failed, when the build
/// output names its script, else the build error.
fn build_failure(components: &[TaskImageComponent], error: &DockerError) -> String {
    let text = error.to_string();
    // The failing step is named last (BuildKit ends with the failing
    // command and the Dockerfile excerpt).
    let failed = components
        .iter()
        .filter_map(|component| {
            text.rfind(&script_in_image(component))
                .map(|at| (at, component))
        })
        .max_by_key(|(at, _)| *at);
    match failed {
        Some((_, component)) => format!(
            "the install script of component '{}' failed while building the task image: {text}",
            component.name
        ),
        None => format!("the task image build failed: {text}"),
    }
}

/// Refuses what would change the Dockerfile's structure: a base with
/// whitespace, a component name outside `[a-z0-9][a-z0-9-]*`. The catalogue
/// validates both; this keeps the builder safe on its own.
pub fn check_definition(image: &TaskImage) -> Result<(), String> {
    let base = &image.base.reference;
    if base.is_empty() || base.chars().any(char::is_whitespace) {
        return Err(format!(
            "the task image base {base:?} is not an image reference"
        ));
    }
    for component in &image.components {
        let name = &component.name;
        let valid = name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(format!("{name:?} is not a task image component name"));
        }
        if component.install.is_none() && name != NARSOR_CLI_COMPONENT {
            return Err(format!("component '{name}' has no install script"));
        }
    }
    Ok(())
}

/// The build argument of a component's layer.
pub fn version_arg(component: &TaskImageComponent) -> String {
    format!(
        "NARSOR_{}_VERSION",
        component.name.to_uppercase().replace('-', "_")
    )
}

pub fn script_file(component: &TaskImageComponent) -> String {
    format!("{}.sh", component.name)
}

pub fn script_in_image(component: &TaskImageComponent) -> String {
    format!("{SCRIPTS_IN_IMAGE}/{}", script_file(component))
}

/// One build argument per component, in order: its `version` output, empty
/// without one.
pub fn build_args(
    components: &[TaskImageComponent],
    versions: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    components
        .iter()
        .map(|component| {
            let value = versions.get(&component.name).cloned().unwrap_or_default();
            (version_arg(component), value)
        })
        .collect()
}

/// The Dockerfile of `image`: the base, a passwd and group entry for
/// `user`, then one layer per component.
pub fn dockerfile(image: &TaskImage, user: UserIds) -> String {
    let UserIds { uid, gid } = user;
    let mut file = format!("FROM {}\nUSER root\n", image.base.reference);
    let _ = writeln!(
        file,
        "RUN grep -q -E '^[^:]*:[^:]*:{gid}:' /etc/group || \
         echo '{IMAGE_USER}:x:{gid}:' >> /etc/group"
    );
    let _ = writeln!(
        file,
        "RUN grep -q -E '^[^:]*:[^:]*:{uid}:' /etc/passwd || \
         echo '{IMAGE_USER}:x:{uid}:{gid}:{IMAGE_USER}:/nonexistent:/bin/sh' >> /etc/passwd"
    );
    for component in &image.components {
        let arg = version_arg(component);
        if component.install.is_none() {
            let _ = writeln!(file, "ARG {arg}");
            let _ = writeln!(file, "COPY {NARSOR_CLI_COMPONENT} {NARSOR_CLI_IN_IMAGE}");
            continue;
        }
        let script = script_in_image(component);
        let _ = writeln!(file, "COPY {} {script}", script_file(component));
        let _ = writeln!(file, "ARG {arg}");
        let _ = writeln!(file, "RUN NARSOR_COMPONENT_VERSION=\"${arg}\" sh {script}");
    }
    file
}

/// Writes the Dockerfile and what each component installs from into
/// `context`: its script, or a copy of `narsor_cli`.
fn write_context(
    context: &Path,
    image: &TaskImage,
    user: UserIds,
    narsor_cli: &Path,
) -> Result<(), String> {
    check_definition(image)?;
    let written = |error: io::Error| format!("cannot write the build context: {error}");
    create_private_dir(context).map_err(written)?;
    for component in &image.components {
        match &component.install {
            Some(script) => {
                fs::write(context.join(script_file(component)), script).map_err(written)?;
            }
            None => {
                copy_program(narsor_cli, &context.join(NARSOR_CLI_COMPONENT)).map_err(|error| {
                    format!(
                        "cannot copy {} for the component '{NARSOR_CLI_COMPONENT}': {error}. \
                         Install narsor-cli next to narsor-controller",
                        narsor_cli.display()
                    )
                })?
            }
        }
    }
    fs::write(context.join("Dockerfile"), dockerfile(image, user)).map_err(written)
}

/// Copies a program so that every user of the image can run it.
fn copy_program(source: &Path, target: &Path) -> io::Result<()> {
    fs::copy(source, target)?;
    fs::set_permissions(target, fs::Permissions::from_mode(0o755))
}

/// Why a `version` script gave no output.
#[derive(Debug)]
pub enum ScriptError {
    Start(io::Error),
    TimedOut(Duration),
    Exited(std::process::ExitStatus),
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start(error) => write!(f, "cannot start: {error}"),
            Self::TimedOut(timeout) => write!(f, "did not end within {}s", timeout.as_secs_f32()),
            Self::Exited(status) => write!(f, "failed ({status})"),
        }
    }
}

/// Runs a `version` script with `sh -c` on the host, with only PATH, HOME
/// and LANG of the controller's environment; returns its trimmed output, at
/// most `cap` bytes of it.
pub fn run_version_script(
    script: &str,
    timeout: Duration,
    cap: usize,
) -> Result<String, ScriptError> {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Its own process group, so a timeout kills what it started too.
        .process_group(0);
    for name in VERSION_SCRIPT_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command.spawn().map_err(ScriptError::Start)?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = (&mut stdout)
            .take(u64::try_from(cap).unwrap_or(u64::MAX))
            .read_to_end(&mut output);
        // Drain the rest so the script does not block on a full pipe.
        let _ = io::copy(&mut stdout, &mut io::sink());
        let _ = sender.send(output);
    });
    let output = match receiver.recv_timeout(timeout) {
        Ok(output) => output,
        Err(_) => {
            kill_group(&mut child);
            return Err(ScriptError::TimedOut(timeout));
        }
    };
    let status = child.wait().map_err(ScriptError::Start)?;
    if !status.success() {
        return Err(ScriptError::Exited(status));
    }
    Ok(String::from_utf8_lossy(&output).trim().to_string())
}

pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// How long a `version` script may run before its version is unknown.
pub const VERSION_SCRIPT_TIMEOUT: Duration = Duration::from_secs(60);

/// How many bytes of a `version` script's output are kept: the longest
/// version a published record may carry.
pub const VERSION_OUTPUT_CAP: usize = 256;

/// Runs a `version` script as [`run_version_script`] does, with
/// [`VERSION_SCRIPT_TIMEOUT`] and [`VERSION_OUTPUT_CAP`]: the script runner
/// of a real check.
pub fn run_version_script_checked(script: &str) -> Result<String, ScriptError> {
    run_version_script(script, VERSION_SCRIPT_TIMEOUT, VERSION_OUTPUT_CAP)
}

/// Runs one `version` script and returns its trimmed output:
/// [`run_version_script_checked`] in production, a fake in tests.
pub type ScriptRunner<'a> = &'a dyn Fn(&str) -> Result<String, ScriptError>;

/// Who started a check. It decides whether the check runs catalog set
/// scripts that the user has not accepted yet (KTD11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckMode {
    /// A check on a timer: a set `version` script runs only when its hash
    /// is accepted.
    Automatic,
    /// "Check now" or a confirmed build: every script runs, and the set
    /// scripts that ran become accepted.
    Manual,
}

/// What a check compares.
#[derive(Debug, Clone, Copy)]
pub struct CheckInput<'a> {
    /// The sealed definition.
    pub image: &'a TaskImage,
    /// The components whose `version` script comes from a catalog set
    /// (`TaskImageConfig::set_version_scripts`).
    pub set_scripts: &'a BTreeSet<String>,
    /// The published record (KTD8); `None` before the first publication.
    pub baseline: Option<&'a TaskImageRecord>,
    pub mode: CheckMode,
    /// The [`version_script_hash`]es of the set scripts the user accepted.
    pub accepted_set_scripts: &'a BTreeSet<String>,
}

/// What a check found and read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckOutcome {
    /// The definition and base findings first, then the component
    /// findings in installation order.
    pub findings: Vec<Finding>,
    /// Problems that did not stop the check, for the user to read.
    pub warnings: Vec<String>,
    /// The set script hashes that this manual check ran, and so accepted.
    /// Always empty for an automatic check.
    pub newly_accepted: BTreeSet<String>,
    /// The non-empty `version` output of every script that ran, by
    /// component: the build arguments of a build that follows.
    pub versions: BTreeMap<String, String>,
    /// The digest of the base: read from the registry for a tag, taken from
    /// the reference for a digest; `None` when it could not be read.
    pub base_digest: Option<String>,
}

/// Compares the sealed definition with the published record (KTD9).
///
/// - Versions: each `version` output against the published version, as
///   text after trimming (R9). A failing or slow script, or one that prints
///   more than one line, makes the version unknown: a warning, not a change
///   (R10).
/// - Scripts: a component whose install or version text differs from the
///   published hash gives [`Finding::ScriptChanged`].
/// - Set scripts (KTD11): in [`CheckMode::Automatic`] a catalog set
///   `version` script whose hash is not accepted does not run. It gives
///   [`Finding::ScriptNotAccepted`] in place of `ScriptChanged`. The hash is
///   compared before the script could run.
/// - Base: only a base named by a tag is checked, by its registry digest
///   (R8). A ready image (no components) whose tag moved gives
///   [`Finding::PublishNewVersion`] (R14). Without Docker the base is not
///   checked ([`Finding::BaseSkipped`]); the versions still are (R11).
/// - Definition: [`Finding::DefinitionChanged`] when the definition hash
///   differs and the script findings do not already explain it (the
///   component names and the base reference are unchanged).
/// - No record: [`Finding::NotPublished`], and every version is a change.
///
/// `available` is what [`DockerTransport::check_available`] answered.
pub fn check(
    input: CheckInput<'_>,
    docker: &dyn DockerTransport,
    available: &DockerResult<String>,
    run_script: ScriptRunner<'_>,
) -> CheckOutcome {
    let image = input.image;
    let mut outcome = CheckOutcome::default();
    let mut component_findings = Vec::new();
    let mut script_findings = false;
    for component in &image.components {
        let published = input.baseline.and_then(|record| {
            record
                .components
                .iter()
                .find(|published| published.name == component.name)
        });
        match not_accepted(&input, component) {
            Some(finding) => {
                component_findings.push(finding);
                script_findings = true;
                continue;
            }
            None => {
                if published
                    .is_some_and(|published| published.script_hash != script_hash(component))
                {
                    component_findings.push(Finding::ScriptChanged {
                        component: component.name.clone(),
                    });
                    script_findings = true;
                }
            }
        }
        if let Some(finding) = check_version(&input, component, published, run_script, &mut outcome)
        {
            component_findings.push(finding);
        }
    }

    match input.baseline {
        None => outcome.findings.push(Finding::NotPublished),
        Some(record) => {
            let same_shape = record.base.reference == image.base.reference
                && record
                    .components
                    .iter()
                    .map(|published| &published.name)
                    .eq(image.components.iter().map(|component| &component.name));
            if record.definition_hash != definition_hash(image) && !(script_findings && same_shape)
            {
                outcome.findings.push(Finding::DefinitionChanged);
            }
        }
    }
    check_base(image, input.baseline, docker, available, &mut outcome);
    outcome.findings.extend(component_findings);
    outcome
}

/// The [`Finding::ScriptNotAccepted`] of a set `version` script that an
/// automatic check must not run. A manual check runs it, so it gives none.
fn not_accepted(input: &CheckInput<'_>, component: &TaskImageComponent) -> Option<Finding> {
    let script = component.version.as_ref()?;
    if input.mode == CheckMode::Manual || !input.set_scripts.contains(&component.name) {
        return None;
    }
    let hash = version_script_hash(script);
    (!input.accepted_set_scripts.contains(&hash)).then(|| Finding::ScriptNotAccepted {
        component: component.name.clone(),
        script_hash: hash,
    })
}

/// Reads the version of `component`, if it has one, and returns its
/// finding: a changed or an unknown version. The version is the output of its
/// `version` script; a program Narsor supplies has this release's.
fn check_version(
    input: &CheckInput<'_>,
    component: &TaskImageComponent,
    published: Option<&TaskImageComponentRecord>,
    run_script: ScriptRunner<'_>,
    outcome: &mut CheckOutcome,
) -> Option<Finding> {
    let from = published.and_then(|published| published.version.clone());
    if component.install.is_none() {
        return version_finding(
            component,
            from,
            narsor_protocol::VERSION.to_string(),
            outcome,
        );
    }
    let script = component.version.as_ref()?;
    let name = &component.name;
    if input.mode == CheckMode::Manual && input.set_scripts.contains(name) {
        let hash = version_script_hash(script);
        if !input.accepted_set_scripts.contains(&hash) {
            outcome.newly_accepted.insert(hash);
        }
    }
    let unknown = |why: String| {
        Some(Finding::ComponentUnknown {
            component: name.clone(),
            warning: format!("the version of component '{name}' is unknown: {why}"),
        })
    };
    let output = match run_script(script) {
        Ok(output) => output.trim().to_string(),
        Err(error) => return unknown(format!("its version script {error}")),
    };
    if output.chars().any(char::is_control) {
        return unknown("its version script printed more than one line".to_string());
    }
    if output.is_empty() {
        return match from {
            Some(_) => unknown("its version script printed nothing".to_string()),
            None => None,
        };
    }
    version_finding(component, from, output, outcome)
}

/// Notes the version `to` of `component` for the build, and returns the
/// finding when it differs from the published version `from`.
fn version_finding(
    component: &TaskImageComponent,
    from: Option<String>,
    to: String,
    outcome: &mut CheckOutcome,
) -> Option<Finding> {
    let name = &component.name;
    outcome.versions.insert(name.clone(), to.clone());
    (from.as_deref().map(str::trim) != Some(to.as_str())).then(|| Finding::ComponentChanged {
        component: name.clone(),
        from,
        to,
    })
}

/// Reads the base digest into `outcome` and adds the base finding: a tag
/// that moved, or [`Finding::BaseSkipped`] when Docker is not available.
fn check_base(
    image: &TaskImage,
    baseline: Option<&TaskImageRecord>,
    docker: &dyn DockerTransport,
    available: &DockerResult<String>,
    outcome: &mut CheckOutcome,
) {
    let reference = &image.base.reference;
    if let Err(error) = available {
        // `BaseSkipped` also tells the frontends that Docker is not
        // available, so it is reported for a base named by digest too.
        outcome.findings.push(Finding::BaseSkipped);
        outcome
            .warnings
            .push(format!("Docker is not available: {error}"));
    }
    if let Ok(ImageReference {
        digest: Some(digest),
        ..
    }) = ImageReference::parse(reference)
    {
        // A base named by digest cannot move: no base check.
        outcome.base_digest = Some(digest.to_string());
        return;
    }
    if available.is_err() {
        return;
    }
    let digest = match docker.registry_digest(reference) {
        Ok(digest) => digest,
        Err(error) => {
            outcome.warnings.push(format!(
                "cannot read the digest of the base image {reference}: {error}"
            ));
            return;
        }
    };
    outcome.base_digest = Some(digest.clone());
    let Some(record) = baseline else {
        return;
    };
    if record.base.reference != *reference || record.base.digest.as_deref() == Some(&digest) {
        return;
    }
    let from = record.base.digest.clone();
    let reference = reference.clone();
    outcome.findings.push(if image.components.is_empty() {
        Finding::PublishNewVersion {
            reference,
            from,
            to: digest,
        }
    } else {
        Finding::BaseNewDigest {
            reference,
            from,
            to: digest,
        }
    });
}

/// `sha256:<64 hex>` of the install and version script texts of
/// `component`: the `script_hash` of its published record.
pub fn script_hash(component: &TaskImageComponent) -> String {
    let texts =
        serde_json::to_vec(&(&component.install, &component.version)).expect("strings serialize");
    format!("sha256:{}", sha256_hex(texts))
}

/// `sha256:<64 hex>` of a `version` script text: what the user accepts for
/// a catalog set script (KTD11).
pub fn version_script_hash(script: &str) -> String {
    format!("sha256:{}", sha256_hex(script))
}

/// The sha256 (64 lower-case hex digits) of the sealed definition: the
/// `definition_hash` of its published record, and the key of its images.
pub fn definition_hash(image: &TaskImage) -> String {
    let canonical = serde_json::to_vec(image).expect("a task image serializes");
    sha256_hex(canonical)
}

/// The sha256 of `bytes` as 64 lower-case hex digits.
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// What a build of a definition produced, for [`published_record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltTaskImage {
    /// The image: a local id with its daemon, or a pushed digest reference.
    pub image: TaskImageReference,
    /// The task user the image was built for.
    pub user: ImageUser,
    /// The digest of the base the build started from, if it was read.
    pub base_digest: Option<String>,
    /// The `version` outputs the build used, by component.
    pub versions: BTreeMap<String, String>,
    /// Tool package images by tool name, each by digest.
    pub tools: BTreeMap<String, String>,
}

/// The record to publish for `built`, an image of the sealed `definition`.
/// A version that is empty after trimming is left out.
pub fn published_record(definition: &TaskImage, built: BuiltTaskImage) -> TaskImageRecord {
    let components = definition
        .components
        .iter()
        .map(|component| TaskImageComponentRecord {
            name: component.name.clone(),
            version: built
                .versions
                .get(&component.name)
                .map(|version| version.trim().to_string())
                .filter(|version| !version.is_empty()),
            script_hash: script_hash(component),
            secrets: component.secrets.iter().map(record_secret).collect(),
            home: component
                .home
                .iter()
                .map(|home| TaskImageHomeSource {
                    from: home.from.clone(),
                    to: home.to.clone(),
                })
                .collect(),
        })
        .collect();
    TaskImageRecord {
        version: TASK_IMAGE_RECORD_VERSION,
        image: built.image,
        user: built.user,
        base: TaskImageBase {
            reference: definition.base.reference.clone(),
            digest: built.base_digest,
        },
        tools: built.tools,
        secrets: definition.secrets.iter().map(record_secret).collect(),
        components,
        definition_hash: definition_hash(definition),
    }
}

fn record_secret(secret: &ComponentSecret) -> TaskImageSecret {
    let (env, file) = match &secret.delivery {
        SecretDelivery::Env(name) => (Some(name.clone()), None),
        SecretDelivery::File(path) => (None, Some(path.clone())),
    };
    TaskImageSecret {
        name: secret.name.clone(),
        env,
        file,
    }
}

#[cfg(test)]
mod check_tests;

#[cfg(test)]
mod tests {
    use narsor_model::domain::ImageSpec;

    use super::*;

    const BASE: &str = "debian:trixie-slim";

    fn component(name: &str, version: Option<&str>) -> TaskImageComponent {
        TaskImageComponent {
            name: name.into(),
            install: Some(format!("echo install {name}\n")),
            version: version.map(str::to_string),
            secrets: Vec::new(),
            home: Vec::new(),
        }
    }

    #[test]
    fn a_version_script_sees_no_controller_environment_and_its_output_is_capped() {
        let names = run_version_script(
            "env | cut -d= -f1 | grep -v -x -e PATH -e HOME -e LANG -e PWD -e SHLVL -e _ | \
             tr '\\n' ' '",
            Duration::from_secs(5),
            1024,
        )
        .unwrap();
        assert_eq!(names, "", "unexpected variables");

        let long = run_version_script("printf '  %0200d\\n' 7", Duration::from_secs(5), 16);
        assert_eq!(long.unwrap(), "00000000000000", "16 bytes, trimmed");

        assert!(run_version_script("echo 1.0; exit 3", Duration::from_secs(5), 64).is_err());
    }

    #[test]
    fn the_dockerfile_adds_the_host_user_then_one_layer_per_component() {
        let image = TaskImage {
            base: ImageSpec::pinned(BASE),
            components: vec![
                component("node-js", Some("echo 22")),
                component("uv", None),
                TaskImageComponent {
                    install: None,
                    ..component(NARSOR_CLI_COMPONENT, None)
                },
            ],
            secrets: Vec::new(),
        };

        let file = dockerfile(
            &image,
            UserIds {
                uid: 1000,
                gid: 100,
            },
        );

        let lines: Vec<&str> = file.lines().collect();
        assert_eq!(
            lines,
            [
                "FROM debian:trixie-slim",
                "USER root",
                "RUN grep -q -E '^[^:]*:[^:]*:100:' /etc/group || \
                 echo 'narsor:x:100:' >> /etc/group",
                "RUN grep -q -E '^[^:]*:[^:]*:1000:' /etc/passwd || \
                 echo 'narsor:x:1000:100:narsor:/nonexistent:/bin/sh' >> /etc/passwd",
                "COPY node-js.sh /opt/narsor/components/node-js.sh",
                "ARG NARSOR_NODE_JS_VERSION",
                "RUN NARSOR_COMPONENT_VERSION=\"$NARSOR_NODE_JS_VERSION\" \
                 sh /opt/narsor/components/node-js.sh",
                "COPY uv.sh /opt/narsor/components/uv.sh",
                "ARG NARSOR_UV_VERSION",
                "RUN NARSOR_COMPONENT_VERSION=\"$NARSOR_UV_VERSION\" sh /opt/narsor/components/uv.sh",
                "ARG NARSOR_NARSOR_CLI_VERSION",
                "COPY narsor-cli /usr/local/bin/narsor-cli",
            ]
        );
    }
}
