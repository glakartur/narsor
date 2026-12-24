//! What the components of `runtime-automation` hand to every script: their
//! secrets, as variables or as files in HOME, and what their `start` scripts
//! made ready.
//!
//! The secrets are made ready before each claim, so nothing of them can fail
//! once a run is claimed:
//!
//! ```text
//! --secrets-source  →  --secrets-dir   mirrored whole, files gone removed
//! --deliver-secret  →  values kept for the run, file secrets into HOME
//! ```
//!
//! The `start` scripts of `--component-start` run once in the life of the
//! worker, before its first run ([`ComponentStart`]). What a script changes
//! in HOME stays for the next one, until the worker is replaced.
//!
//! What cannot be made ready goes into the body of the claim
//! ([`ObserverClaimRequest`]): the server then hands out no run and shows
//! the owner why. No message holds a secret's value.

use std::path::Path;
use std::time::Duration;

use narsor_model::domain::{SecretDelivery, SecretGrant};
use narsor_protocol::controller::ObserverClaimRequest;
use narsor_shared::component_start::{StartScripts, TIME_LIMIT};
use narsor_shared::home_files::{clear_target, mirror_secrets, remove_any, write_private};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::worker::{read_secret_bytes, secret_text, Masker, SecretProblem, WorkerOptions};

/// Most bytes of a problem sent to the server, which shows less of it.
const MAX_PROBLEM_BYTES: usize = 2000;

/// Pause before `start` scripts that failed run again.
const START_RETRY: Duration = Duration::from_secs(60);

/// The `start` scripts of the components, which run before the first run of
/// this worker. While they fail no run is claimed, and they are tried again
/// after [`START_RETRY`]: what they need can come back without a new version.
#[derive(Debug, Default)]
pub(crate) struct ComponentStart(Mutex<Started>);

#[derive(Debug, Default)]
enum Started {
    #[default]
    NotYet,
    Failed {
        problem: String,
        at: Instant,
    },
    Done,
}

impl ComponentStart {
    /// Why no script can run yet, if none can. Runs the `start` scripts when
    /// it is their time; no problem of them shows a secret of `ready`.
    pub(crate) async fn problem(
        &self,
        options: &WorkerOptions,
        ready: &Deliveries,
    ) -> Option<String> {
        if options.component_start.is_empty() {
            return None;
        }
        let mut started = self.0.lock().await;
        match &*started {
            Started::Done => return None,
            Started::Failed { problem, at } if at.elapsed() < START_RETRY => {
                return Some(problem.clone())
            }
            Started::Failed { .. } | Started::NotYet => {}
        }
        let failed = run_start_scripts(options, ready).await.err();
        *started = match &failed {
            Some(problem) => {
                tracing::warn!(%problem, "observer worker: a component cannot start");
                Started::Failed {
                    problem: problem.clone(),
                    at: Instant::now(),
                }
            }
            None => Started::Done,
        };
        failed
    }
}

async fn run_start_scripts(options: &WorkerOptions, ready: &Deliveries) -> Result<(), String> {
    let home = options.home().ok_or("the 'start' scripts have no HOME")?;
    let mut masker = ready.masker.clone();
    masker.merge(&options.known_secrets);
    if let Some(dir) = &options.secrets_dir {
        masker.add_directory(dir);
    }
    let scripts = StartScripts {
        mounts: options.component_start.clone(),
        home: home.to_path_buf(),
        work_dir: options.work_dir.clone(),
        path: options.path_of_scripts(),
        masker,
        // The worker always runs from the image of the version of the script.
        remedy: "Restore the previous version of the catalogue, or approve a corrected script"
            .to_string(),
        time_limit: TIME_LIMIT,
    };
    tokio::task::spawn_blocking(move || scripts.run())
        .await
        .map_err(|error| format!("the 'start' scripts stopped: {error}"))?
        .map_err(|problem| problem.to_string())
}

/// What is ready for the next run.
#[derive(Default)]
pub(crate) struct Deliveries {
    /// The secrets delivered as variables: `(variable, value)`.
    pub(crate) env: Vec<(String, String)>,
    /// Masks the value of every secret read.
    pub(crate) masker: Masker,
    /// What is not ready, for the claim.
    pub(crate) claim: ObserverClaimRequest,
}

impl Deliveries {
    /// Brings the secrets directory and the file secrets up to date and reads the
    /// secrets of the components.
    pub(crate) fn prepare(options: &WorkerOptions) -> Self {
        let mut ready = Self::default();
        let mut problems = Vec::new();
        let unreadable = mirrored(options, &mut problems);
        let home = options.home();

        for secret in &options.component_secrets {
            let name = &secret.name;
            let read = match (&options.secrets_dir, unreadable.contains(name)) {
                (_, true) => Err(SecretProblem::Unusable("it cannot be read".to_string())),
                (None, _) => Err(SecretProblem::Missing),
                (Some(dir), _) => read_secret_bytes(&dir.join(name)),
            };
            let delivered = read.and_then(|bytes| ready.deliver(home, secret, bytes));
            let Err(problem) = delivered else {
                continue;
            };
            if let (Some(home), SecretDelivery::File(target)) = (home, &secret.delivery) {
                // A value taken away does not stay in HOME.
                let _ = clear_target(home, Path::new(target))
                    .and_then(|()| remove_any(&home.join(target)));
            }
            match problem {
                SecretProblem::Missing if ready.claim.missing_secrets.contains(name) => {}
                SecretProblem::Missing => ready.claim.missing_secrets.push(name.clone()),
                SecretProblem::Unusable(problem) => {
                    problems.push(format!("the secret '{name}' cannot be used: {problem}"));
                }
            }
        }
        if !problems.is_empty() {
            let problem = problems.join("; ");
            tracing::warn!(%problem, "observer worker: cannot prepare what the scripts get");
            ready.claim.problem = Some(bounded(problem));
        }
        ready
    }

    /// Says `problem` in the claim too.
    pub(crate) fn add_problem(&mut self, problem: String) {
        let problems = self.claim.problem.take().into_iter().chain([problem]);
        self.claim.problem = Some(bounded(problems.collect::<Vec<_>>().join("; ")));
    }

    fn deliver(
        &mut self,
        home: Option<&Path>,
        secret: &SecretGrant,
        bytes: Vec<u8>,
    ) -> Result<(), SecretProblem> {
        match &secret.delivery {
            SecretDelivery::Env(variable) => {
                let value = secret_text(bytes)?;
                self.masker.add_value(&value);
                self.env.push((variable.clone(), value));
            }
            SecretDelivery::File(target) => {
                self.masker.add_lines(&String::from_utf8_lossy(&bytes));
                let home = home.ok_or_else(|| {
                    SecretProblem::Unusable("the scripts have no HOME".to_string())
                })?;
                clear_target(home, Path::new(target))
                    .and_then(|()| write_private(&home.join(target), &bytes, false))
                    .map_err(|error| {
                        SecretProblem::Unusable(format!(
                            "it cannot be written to ~/{target}: {}",
                            error.source
                        ))
                    })?;
            }
        }
        Ok(())
    }

    /// Why no script can run with these, if none can.
    pub(crate) fn lacks(&self) -> Option<String> {
        if let Some(problem) = &self.claim.problem {
            return Some(problem.clone());
        }
        (!self.claim.missing_secrets.is_empty()).then(|| {
            format!(
                "the secrets of the runtime have no value: {}",
                self.claim.missing_secrets.join(", ")
            )
        })
    }
}

/// Mirrors `--secrets-source` into `--secrets-dir`; returns the names of the
/// secrets it cannot read.
fn mirrored(options: &WorkerOptions, problems: &mut Vec<String>) -> Vec<String> {
    let (Some(source), Some(dir)) = (&options.secrets_source, &options.secrets_dir) else {
        return Vec::new();
    };
    match mirror_secrets(source, dir) {
        Ok(unreadable) => unreadable
            .into_iter()
            .map(|(secret, error)| {
                tracing::warn!(%error, %secret, "observer worker: cannot read a secret");
                secret
            })
            .collect(),
        Err(error) => {
            problems.push(format!("cannot copy the secrets: {error}"));
            Vec::new()
        }
    }
}

fn bounded(mut problem: String) -> String {
    let mut end = problem.len().min(MAX_PROBLEM_BYTES);
    while !problem.is_char_boundary(end) {
        end -= 1;
    }
    problem.truncate(end);
    problem
}
