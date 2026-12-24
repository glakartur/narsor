//! The files and `start` scripts of components inside a container: what a
//! controller mounts there, and how the runner and the automation worker run
//! it before their work.
//!
//! A controller gives each component one read-only directory:
//!
//! ```text
//! component.json   the hashes, paths and modes (`ComponentStartManifest`)
//! start            the script, if the component has one
//! files/<path>     its files
//! ```
//!
//! In Kubernetes the directory comes from a ConfigMap: its files are links and
//! have lost their executable bit. So nobody reads the mount but
//! [`StartScripts::run`], which makes a private copy with the modes of
//! `component.json`. A script finds the copy in every mode at the same
//! variable, [`FILES_ENV`].

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use narsor_protocol::controller::ComponentStartManifest;
use sha2::{Digest as _, Sha256};

use crate::home_files::{create_private_dir, remove_any, write_private};
use crate::masking::Masker;

/// The name of the manifest in the directory of a component.
pub const MANIFEST_FILE: &str = "component.json";

/// The name of the script in the directory of a component.
pub const SCRIPT_FILE: &str = "start";

/// The folder of the files in the directory of a component.
pub const FILES_DIR: &str = "files";

/// The variable that names the directory with the files of its component to a
/// `start` script. The directory does not exist when the component has no
/// files, so that a script can test for it.
pub const FILES_ENV: &str = "NARSOR_COMPONENT_FILES";

/// How long one `start` script may run.
pub const TIME_LIMIT: Duration = Duration::from_secs(60);

/// The shell of the scripts, that of the `install` scripts too.
const SHELL: &str = "sh";

/// The most bytes of the end of the output that a problem shows.
const SHOWN_OUTPUT: usize = 800;

/// The most bytes of the end of the output that are kept for it: enough to
/// find a secret of several lines in it.
const KEPT_OUTPUT: usize = 64 * 1024;

/// How long the output is read after the process group is gone. Only a process
/// that left the group can hold it open longer.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Why the work of a container may not begin. It names the component and never
/// holds a known secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("component '{component}': {text}")]
pub struct StartProblem {
    /// The component, or the mount when it cannot be told.
    pub component: String,
    text: String,
}

/// The components of a container, before its work.
#[derive(Debug, Clone)]
pub struct StartScripts {
    /// The mounted directory of each component, in the order the scripts run.
    pub mounts: Vec<PathBuf>,
    /// The private HOME, also the working directory of the scripts.
    pub home: PathBuf,
    /// Where the private copies of the files are made.
    pub work_dir: PathBuf,
    /// The `PATH` of the scripts.
    pub path: String,
    /// The secrets that no problem may show.
    pub masker: Masker,
    /// What the owner can do when a script fails.
    pub remedy: String,
    /// [`TIME_LIMIT`].
    pub time_limit: Duration,
}

impl StartScripts {
    /// Runs the script of each component, one after the other, and ends the
    /// complete process group of each before the next one. The first problem
    /// stops the rest. Blocks for the time the scripts take.
    pub fn run(&self) -> Result<(), StartProblem> {
        self.mounts.iter().try_for_each(|mount| self.start(mount))
    }

    fn start(&self, mount: &Path) -> Result<(), StartProblem> {
        let manifest = read_manifest(mount).map_err(|text| StartProblem {
            component: mount.display().to_string(),
            text,
        })?;
        let refused = |text: String| StartProblem {
            component: manifest.component.clone(),
            text,
        };
        let copy = PrivateCopy::of(mount, &manifest, &self.work_dir).map_err(refused)?;
        if manifest.script.is_none() {
            return Ok(());
        }
        let ended = self
            .execute(&copy)
            .map_err(|error| refused(format!("its 'start' script cannot run: {error}")))?;
        let how = match ended.status {
            Some(status) if status.success() => return Ok(()),
            Some(status) => match (status.code(), status.signal()) {
                (Some(code), _) => format!("failed with exit code {code}"),
                (None, signal) => format!("was ended by signal {}", signal.unwrap_or_default()),
            },
            None => format!("did not end within {} s", self.time_limit.as_secs()),
        };
        let output = shown_end(&self.masker.mask(&ended.output));
        let said = if output.is_empty() {
            "it printed nothing".to_string()
        } else {
            format!("the end of its output: {output}")
        };
        Err(refused(format!(
            "its 'start' script {how}. {}; {said}",
            self.remedy
        )))
    }

    fn execute(&self, copy: &PrivateCopy) -> io::Result<Ended> {
        let (output, for_stdout) = io::pipe()?;
        let mut command = Command::new(SHELL);
        command
            .arg(copy.0.join(SCRIPT_FILE))
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", &self.home)
            .env(FILES_ENV, copy.0.join(FILES_DIR))
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stderr(for_stdout.try_clone()?)
            .stdout(for_stdout)
            .process_group(0);
        let mut child = command.spawn()?;
        // It holds the write end of the pipe, which must close with the script.
        drop(command);
        let (send, received) = mpsc::channel();
        thread::spawn(move || read_end(output, &send));

        let status = wait_at_most(&mut child, self.time_limit);
        // Also after a normal end: nothing that the script left behind runs
        // beside the work.
        end_group(&mut child);
        let mut end = Vec::new();
        let until = Instant::now() + DRAIN_TIMEOUT;
        while let Ok(read) = received.recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            end = read;
        }
        Ok(Ended {
            status: status?,
            output: String::from_utf8_lossy(&end).into_owned(),
        })
    }
}

/// How a script ended.
struct Ended {
    /// `None` when its time was up.
    status: Option<ExitStatus>,
    /// The end of what it printed on both streams.
    output: String,
}

/// The status of `child`, or `None` when it still runs after `limit`.
fn wait_at_most(child: &mut Child, limit: Duration) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn end_group(child: &mut Child) {
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: `killpg` takes two integers and touches no memory of ours.
        // `pgid` is the group that `process_group(0)` made for this child.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    let _ = child.wait();
}

/// Reads `output` to its end and sends the last [`KEPT_OUTPUT`] bytes after
/// each read: a process that left the group can keep the pipe open.
fn read_end(mut output: io::PipeReader, send: &mpsc::Sender<Vec<u8>>) {
    let mut kept = VecDeque::new();
    let mut cut = false;
    let mut buffer = [0; 8192];
    while let Ok(read @ 1..) = output.read(&mut buffer) {
        kept.extend(&buffer[..read]);
        let extra = kept.len().saturating_sub(KEPT_OUTPUT);
        cut |= extra > 0;
        kept.drain(..extra);
        // Without the first line of a cut output: a secret in it can have
        // lost its beginning, and then nothing would find it.
        let from = match cut {
            true => kept
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(kept.len(), |end| end + 1),
            false => 0,
        };
        if send
            .send(kept.iter().skip(from).copied().collect())
            .is_err()
        {
            return;
        }
    }
}

/// The last [`SHOWN_OUTPUT`] bytes of `output`, on a character boundary.
fn shown_end(output: &str) -> String {
    let output = output.trim();
    let from = output.len().saturating_sub(SHOWN_OUTPUT);
    let from = (from..=output.len())
        .find(|at| output.is_char_boundary(*at))
        .unwrap_or(output.len());
    match from {
        0 => output.to_string(),
        _ => format!("…{}", &output[from..]),
    }
}

fn read_manifest(mount: &Path) -> Result<ComponentStartManifest, String> {
    let file = mount.join(MANIFEST_FILE);
    let bytes =
        fs::read(&file).map_err(|error| format!("{} cannot be read: {error}", file.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not usable: {error}", file.display()))
}

/// The plain copy of the directory of one component that its script gets;
/// removed when dropped. A script therefore copies a file and never links it.
struct PrivateCopy(PathBuf);

impl PrivateCopy {
    fn of(
        mount: &Path,
        manifest: &ComponentStartManifest,
        work_dir: &Path,
    ) -> Result<Self, String> {
        let copy = Self(work_dir.join(format!("narsor-component-{:016x}", rand::random::<u64>())));
        let unwritten = |error| format!("its files cannot be copied: {error}");
        create_private_dir(&copy.0).map_err(unwritten)?;
        let files = manifest.files.iter().map(|(path, file)| {
            let path = format!("{FILES_DIR}/{path}");
            (path, &file.sha256, file.executable)
        });
        let script = manifest
            .script
            .iter()
            .map(|sha256| (SCRIPT_FILE.to_string(), sha256, false));
        for (path, sha256, executable) in files.chain(script) {
            let bytes = fs::read(mount.join(&path))
                .map_err(|error| format!("'{path}' cannot be read: {error}"))?;
            if !has_digest(&bytes, sha256) {
                return Err(format!(
                    "'{path}' is not the file of the approved catalogue: its hash is different"
                ));
            }
            write_private(&copy.0.join(&path), &bytes, executable).map_err(unwritten)?;
        }
        Ok(copy)
    }
}

impl Drop for PrivateCopy {
    fn drop(&mut self) {
        if let Err(error) = remove_any(&self.0) {
            eprintln!("Cannot remove the copy of a component: {error}");
        }
    }
}

/// Whether `bytes` have the SHA-256 `sha256`, 64 lower-case hex digits.
pub fn has_digest(bytes: &[u8], sha256: &str) -> bool {
    let digest = Sha256::digest(bytes);
    let digits: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    digits == sha256
}

#[cfg(test)]
mod tests {
    use super::*;
    use narsor_protocol::controller::CatalogueFile;
    use std::os::unix::fs::PermissionsExt as _;

    const SECRET: &str = "glpat-0123456789";

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Dir {
        fn new() -> Self {
            let id: u64 = rand::random();
            let dir = std::env::temp_dir().join(format!("narsor-component-start-{id:x}"));
            for sub in ["home", "work"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self(dir)
        }

        /// A mount as Kubernetes shows a ConfigMap: links to flat files, none
        /// of them executable.
        fn mount(
            &self,
            component: &str,
            script: Option<&str>,
            files: &[(&str, &str, bool)],
        ) -> PathBuf {
            let mount = self.0.join(component);
            let data = mount.join("..data");
            fs::create_dir_all(&data).unwrap();
            let mut entry = 0;
            let mut add = |path: &str, content: &str| {
                entry += 1;
                let flat = data.join(format!("f{entry}"));
                fs::write(&flat, content).unwrap();
                fs::create_dir_all(mount.join(path).parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(&flat, mount.join(path)).unwrap();
            };
            let digest = |content: &str| {
                let digest = Sha256::digest(content);
                digest
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            };
            let manifest = ComponentStartManifest {
                component: component.to_string(),
                script: script.map(digest),
                files: files
                    .iter()
                    .map(|(path, content, executable)| {
                        let file = CatalogueFile {
                            sha256: digest(content),
                            executable: *executable,
                        };
                        (path.to_string(), file)
                    })
                    .collect(),
            };
            add(MANIFEST_FILE, &serde_json::to_string(&manifest).unwrap());
            script.iter().for_each(|script| add(SCRIPT_FILE, script));
            for (path, content, _) in files {
                add(&format!("{FILES_DIR}/{path}"), content);
            }
            mount
        }

        fn scripts(&self, mounts: Vec<PathBuf>) -> StartScripts {
            StartScripts {
                mounts,
                home: self.0.join("home"),
                work_dir: self.0.join("work"),
                path: std::env::var("PATH").unwrap(),
                masker: Masker::new([SECRET]),
                remedy: "Restore the previous version".to_string(),
                time_limit: Duration::from_secs(20),
            }
        }

        fn home(&self, path: &str) -> PathBuf {
            self.0.join("home").join(path)
        }
    }

    #[test]
    fn a_script_copies_its_files_with_their_paths_and_modes_into_home() {
        let dir = Dir::new();
        let agent = dir.mount(
            "agent",
            Some("cp -r \"$NARSOR_COMPONENT_FILES/.\" \"$HOME/\"\nenv > \"$HOME/env\"\n"),
            &[
                ("AGENTS.md", "rules", false),
                ("skills/review/SKILL.md", "review", false),
                ("bin/tool", "#!/bin/sh\necho ran\n", true),
            ],
        );
        // Runs after the first, and gets no directory for its files.
        let second = dir.mount(
            "second",
            Some("[ -f AGENTS.md ] && [ ! -e \"$NARSOR_COMPONENT_FILES\" ] && touch second\n"),
            &[],
        );

        dir.scripts(vec![agent, second]).run().unwrap();

        assert_eq!(fs::read_to_string(dir.home("AGENTS.md")).unwrap(), "rules");
        let skill = dir.home("skills/review/SKILL.md");
        assert!(fs::symlink_metadata(&skill).unwrap().is_file());
        assert_eq!(fs::read_to_string(skill).unwrap(), "review");
        let ran = Command::new(dir.home("bin/tool")).output().unwrap();
        assert_eq!(ran.stdout, b"ran\n");
        let mode = fs::metadata(dir.home("AGENTS.md"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0);
        assert!(dir.home("second").exists());
        let env = fs::read_to_string(dir.home("env")).unwrap();
        let mut names: Vec<_> = env
            .lines()
            .filter_map(|line| Some(line.split_once('=')?.0))
            // What the shell sets by itself.
            .filter(|name| !["PWD", "OLDPWD", "SHLVL", "_"].contains(name))
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["HOME", FILES_ENV, "PATH"]);
        assert_eq!(fs::read_dir(dir.0.join("work")).unwrap().count(), 0);
    }

    #[test]
    fn a_script_that_does_not_succeed_stops_the_start_and_leaves_no_process() {
        // (script, what the problem says)
        let cases = [
            ("no-such-tool; exit 7", "failed with exit code 7. Restore"),
            (
                "echo $$ > pid; sleep 600 & echo waits; wait",
                "did not end within 1 s",
            ),
            ("kill -9 $$", "was ended by signal 9"),
            ("echo token glpat-0123456789; exit 1", "token [masked]"),
        ];
        for (script, expected) in cases {
            let dir = Dir::new();
            let broken = dir.mount("team/broken", Some(script), &[]);
            let never = dir.mount("never", Some("touch never"), &[]);
            let mut scripts = dir.scripts(vec![broken, never]);
            scripts.time_limit = Duration::from_secs(1);

            let problem = scripts.run().unwrap_err().to_string();

            assert!(
                problem.starts_with("component 'team/broken': "),
                "{problem}"
            );
            assert!(problem.contains(expected), "{problem}");
            assert!(!problem.contains(SECRET), "{problem}");
            assert!(!dir.home("never").exists());
            if let Ok(pid) = fs::read_to_string(dir.home("pid")) {
                let group: i32 = pid.trim().parse().unwrap();
                // SAFETY: signal 0 only asks whether the group exists. A
                // killed process is there until its new parent collects it.
                let runs = || unsafe { libc::killpg(group, 0) } == 0;
                let until = Instant::now() + Duration::from_secs(10);
                while runs() {
                    assert!(Instant::now() < until, "the group still runs");
                    thread::sleep(POLL_INTERVAL);
                }
            }
        }
    }

    #[test]
    fn a_file_that_is_not_the_approved_one_stops_the_start() {
        let dir = Dir::new();
        let mount = dir.mount("agent", Some("touch ran"), &[("AGENTS.md", "rules", false)]);
        fs::write(mount.join("files/AGENTS.md"), "other rules").unwrap();

        let problem = dir.scripts(vec![mount]).run().unwrap_err().to_string();

        assert!(
            problem.starts_with("component 'agent': 'files/AGENTS.md' is not the file"),
            "{problem}"
        );
        assert!(!dir.home("ran").exists());
    }
}
