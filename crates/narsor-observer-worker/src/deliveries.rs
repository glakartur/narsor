//! What the components of `runtime-automation` hand to every script: their
//! secrets, as variables or as files in HOME, and copies of host files.
//!
//! Everything is made ready before each claim, so nothing of it can fail
//! once a run is claimed:
//!
//! ```text
//! --secrets-source  →  --secrets-dir   mirrored whole, files gone removed
//! --home-source     →  HOME            copied over what a script left there
//! --deliver-secret  →  values kept for the run, file secrets into HOME
//! ```
//!
//! What cannot be made ready goes into the body of the claim
//! ([`ObserverClaimRequest`]): the server then hands out no run and shows
//! the owner why. No message holds a secret's value.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use narsor_model::domain::{SecretDelivery, SecretGrant};
use narsor_protocol::controller::ObserverClaimRequest;
use narsor_shared::home_files::{
    clear_target, copy_home_source, mirror_secrets, remove_any, write_private, FileError,
    HomeSource,
};

use crate::worker::{read_secret_bytes, secret_text, Masker, SecretProblem, WorkerOptions};

/// Most bytes of a problem sent to the server, which shows less of it.
const MAX_PROBLEM_BYTES: usize = 2000;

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
    /// Brings the secrets directory and HOME up to date and reads the
    /// secrets of the components.
    pub(crate) fn prepare(options: &WorkerOptions) -> Self {
        let mut ready = Self::default();
        let mut problems = Vec::new();
        let unreadable = mirrored(options, &mut problems);
        let home = options.home();

        // A directory before what lies inside it.
        let mut sources: Vec<&HomeSource> = options.home_sources.iter().collect();
        sources.sort_by(|left, right| left.target.cmp(&right.target));
        for source in sources {
            problems.extend(copy_host_files(home, source).err());
        }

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

fn copy_host_files(home: Option<&Path>, source: &HomeSource) -> Result<(), String> {
    let target = source.target.display();
    let home = home.ok_or_else(|| format!("the scripts have no HOME for ~/{target}"))?;
    let path: PathBuf = home.join(&source.target);
    if let Err(error) = fs::metadata(&source.source) {
        if error.kind() == io::ErrorKind::NotFound {
            let _ = clear_target(home, &source.target).and_then(|()| remove_any(&path));
            return Err(format!(
                "the host files for ~/{target} do not exist any more or may not be copied (the \
                 log of narsor-controller names the reason)"
            ));
        }
    }
    clear_target(home, &source.target)
        .and_then(|()| copy_home_source(&source.source, &path))
        .map_err(|error: FileError| {
            format!(
                "cannot copy the host files for ~/{target}: {}",
                error.source
            )
        })
}

fn bounded(mut problem: String) -> String {
    let mut end = problem.len().min(MAX_PROBLEM_BYTES);
    while !problem.is_char_boundary(end) {
        end -= 1;
    }
    problem.truncate(end);
    problem
}
