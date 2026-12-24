//! The task image build of the approval of a catalogue (KTD12): the Dockerfile of a sealed
//! [`TaskImage`], its build context, the `version` scripts, and one build.
//!
//! The Dockerfile starts from the base, adds a passwd and group entry for
//! the user the task runs as, then one layer per component: its install
//! script, run with the component's `version` output as a build argument,
//! so a new version rebuilds that layer and the ones after it. A component
//! without an install script has only secrets and adds nothing to the image.
//!
//! [`published_record`] makes the record of a build.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use narsor_model::domain::runtime_catalog::component_name_problem;
use narsor_model::domain::{record_secret, TaskImage, TaskImageComponent};
use narsor_protocol::controller::{
    ImageUser, TaskImageBase, TaskImageComponentRecord, TaskImageRecord, TaskImageReference,
    TaskImageSecret, TASK_IMAGE_RECORD_VERSION,
};
use narsor_shared::cancel::CancelToken;
use narsor_shared::process_group::end_with_this_thread;
use sha2::{Digest as _, Sha256};

use crate::docker::{BuildRequest, DockerError, DockerTransport, ImageInfo, UserIds};
use crate::supervise::{supervise, Limits, Stopped};

/// Builds `image` for `user` in the fresh directory `context` as `tag`,
/// with `versions` as the components' build arguments and `labels` on the
/// image; removes `context` when done.
pub fn build(
    docker: &dyn DockerTransport,
    context: &Path,
    image: &TaskImage,
    user: UserIds,
    versions: &BTreeMap<String, String>,
    tag: String,
    labels: BTreeMap<String, String>,
) -> Result<ImageInfo, String> {
    let result = write_context(context, image, user)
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

/// The label with the id of the instance whose catalogue defines the image,
/// on the images that a client built for an approval.
pub const INSTANCE_LABEL: &str = "io.narsor.instance";

/// The label with the build time (RFC 3339).
pub const BUILT_AT_LABEL: &str = "io.narsor.built-at";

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

/// The components that add a layer to the image: those with an install
/// script.
pub fn installed(components: &[TaskImageComponent]) -> impl Iterator<Item = &TaskImageComponent> {
    components
        .iter()
        .filter(|component| component.install.is_some())
}

/// Whether `image` is a ready image: its base runs as it is, by digest.
pub fn is_ready_image(image: &TaskImage) -> bool {
    installed(&image.components).next().is_none()
}

/// Refuses what would change the Dockerfile's structure: a base with
/// whitespace, a name that is not one of a component. The catalogue
/// validates both; this keeps the builder safe on its own.
pub fn check_definition(image: &TaskImage) -> Result<(), String> {
    let base = &image.base.reference;
    if base.is_empty() || base.chars().any(char::is_whitespace) {
        return Err(format!(
            "the task image base {base:?} is not an image reference"
        ));
    }
    for component in &image.components {
        if let Some(problem) = component_name_problem(&component.name) {
            return Err(format!("component name {problem}"));
        }
    }
    Ok(())
}

/// The build argument of a component's layer. The lower-case `_slash_` keeps
/// `team/glab` apart from every plain name.
pub fn version_arg(component: &TaskImageComponent) -> String {
    format!(
        "NARSOR_{}_VERSION",
        component
            .name
            .to_uppercase()
            .replace('-', "_")
            .replace('/', "_slash_")
    )
}

/// The file of a component's install script in the build context: a flat
/// name, and no component name has a `.`.
pub fn script_file(component: &TaskImageComponent) -> String {
    format!("{}.sh", component.name.replace('/', "."))
}

pub fn script_in_image(component: &TaskImageComponent) -> String {
    format!("{SCRIPTS_IN_IMAGE}/{}", script_file(component))
}

/// One build argument per installed component, in order: its `version`
/// output, empty without one.
pub fn build_args(
    components: &[TaskImageComponent],
    versions: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    installed(components)
        .map(|component| {
            let value = versions.get(&component.name).cloned().unwrap_or_default();
            (version_arg(component), value)
        })
        .collect()
}

/// The Dockerfile of `image`: the base, a passwd and group entry for
/// `user`, then one layer per installed component.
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
    for component in installed(&image.components) {
        let arg = version_arg(component);
        let script = script_in_image(component);
        let _ = writeln!(file, "COPY {} {script}", script_file(component));
        let _ = writeln!(file, "ARG {arg}");
        let _ = writeln!(file, "RUN NARSOR_COMPONENT_VERSION=\"${arg}\" sh {script}");
    }
    file
}

/// Writes the Dockerfile and the install scripts into `context`.
fn write_context(context: &Path, image: &TaskImage, user: UserIds) -> Result<(), String> {
    check_definition(image)?;
    let written = |error: io::Error| format!("cannot write the build context: {error}");
    create_private_dir(context).map_err(written)?;
    for component in &image.components {
        if let Some(script) = &component.install {
            fs::write(context.join(script_file(component)), script).map_err(written)?;
        }
    }
    fs::write(context.join("Dockerfile"), dockerfile(image, user)).map_err(written)
}

/// Why a `version` script gave no output.
#[derive(Debug)]
pub enum ScriptError {
    Start(io::Error),
    TimedOut(Duration),
    Cancelled,
    Exited(std::process::ExitStatus),
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start(error) => write!(f, "cannot start: {error}"),
            Self::TimedOut(timeout) => write!(f, "did not end within {}s", timeout.as_secs_f32()),
            Self::Cancelled => write!(f, "was cancelled"),
            Self::Exited(status) => write!(f, "failed ({status})"),
        }
    }
}

/// Where and how long a `version` script runs.
pub struct ScriptRun<'a> {
    /// Its working directory; `None`: that of this process.
    pub dir: Option<&'a Path>,
    pub timeout: Duration,
    /// How many bytes of its output are kept.
    pub cap: usize,
    pub cancel: &'a CancelToken,
}

/// Runs a `version` script with `sh -c` on the host, with only PATH, HOME and
/// LANG of the environment; returns its trimmed output. When it returns,
/// nothing is left of the process group of the script, also when the script
/// ended by itself.
pub fn run_version_script(script: &str, run: &ScriptRun<'_>) -> Result<String, ScriptError> {
    if run.cancel.is_cancelled() {
        return Err(ScriptError::Cancelled);
    }
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Its own process group, so a stop ends what it started too.
        .process_group(0);
    if let Some(dir) = run.dir {
        command.current_dir(dir);
    }
    for name in VERSION_SCRIPT_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    end_with_this_thread(&mut command);
    let child = command.spawn().map_err(ScriptError::Start)?;
    let limits = Limits {
        timeout: run.timeout,
        cancel: run.cancel,
        stop_grace: Duration::ZERO,
        ends_leftovers: true,
    };
    let mut output = Vec::new();
    let status = supervise(child, &limits, &mut |_, bytes| {
        let kept = bytes.len().min(run.cap - output.len());
        output.extend_from_slice(&bytes[..kept]);
    })
    .map_err(|stopped| match stopped {
        Stopped::TimedOut => ScriptError::TimedOut(run.timeout),
        Stopped::Cancelled => ScriptError::Cancelled,
        Stopped::Wait(error) => ScriptError::Start(error),
    })?;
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

/// `sha256:<64 hex>` of the install and version script texts of
/// `component`: the `script_hash` of its published record.
pub fn script_hash(component: &TaskImageComponent) -> String {
    let texts =
        serde_json::to_vec(&(&component.install, &component.version)).expect("strings serialize");
    format!("sha256:{}", sha256_hex(texts))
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
}

/// The record to publish for `built`, an image of the sealed `definition`.
/// A version that is empty after trimming is left out. It never has `tools`
/// or image-level `secrets`: only records of older versions do.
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
            secrets: record_secrets(component),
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
        tools: BTreeMap::new(),
        secrets: Vec::new(),
        components,
        definition_hash: definition_hash(definition),
    }
}

/// The secrets of `component` as its published record names them.
pub fn record_secrets(component: &TaskImageComponent) -> Vec<TaskImageSecret> {
    component
        .secrets
        .iter()
        .map(|secret| record_secret(&secret.name, &secret.delivery))
        .collect()
}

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
        }
    }

    #[test]
    fn a_version_script_sees_no_other_environment_and_its_output_is_capped() {
        let run_version_script = |script: &str, cap| {
            let run = ScriptRun {
                dir: None,
                timeout: Duration::from_secs(5),
                cap,
                cancel: &CancelToken::default(),
            };
            super::run_version_script(script, &run)
        };
        let names = run_version_script(
            "env | cut -d= -f1 | grep -v -x -e PATH -e HOME -e LANG -e PWD -e SHLVL -e _ | \
             tr '\\n' ' '",
            1024,
        )
        .unwrap();
        assert_eq!(names, "", "unexpected variables");

        let long = run_version_script("printf '  %0200d\\n' 7", 16);
        assert_eq!(long.unwrap(), "00000000000000", "16 bytes, trimmed");

        assert!(run_version_script("echo 1.0; exit 3", 64).is_err());
    }

    #[test]
    fn the_dockerfile_adds_the_host_user_then_one_layer_per_installed_component() {
        let image = TaskImage {
            base: ImageSpec::pinned(BASE),
            components: vec![
                component("node-js", Some("echo 22")),
                component("uv", None),
                component("team-glab", None),
                component("team/glab", None),
                TaskImageComponent {
                    install: None,
                    ..component("jira-api", None)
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
                "COPY team-glab.sh /opt/narsor/components/team-glab.sh",
                "ARG NARSOR_TEAM_GLAB_VERSION",
                "RUN NARSOR_COMPONENT_VERSION=\"$NARSOR_TEAM_GLAB_VERSION\" \
                 sh /opt/narsor/components/team-glab.sh",
                "COPY team.glab.sh /opt/narsor/components/team.glab.sh",
                "ARG NARSOR_TEAM_slash_GLAB_VERSION",
                "RUN NARSOR_COMPONENT_VERSION=\"$NARSOR_TEAM_slash_GLAB_VERSION\" \
                 sh /opt/narsor/components/team.glab.sh",
            ]
        );
    }
}
