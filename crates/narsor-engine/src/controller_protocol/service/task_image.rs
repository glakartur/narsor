//! The image of each runtime in the active catalogue, where the images of the
//! next version must go, and the admission rules that hold tasks while there
//! is no catalogue, no image for the runner, or no Docker on the controller.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use narsor_protocol::controller::{
    docker_does_not_answer, ActiveRuntime, ActiveRuntimeQuery, ImageCapability, PublishedTaskImage,
    RuntimeKey, RuntimeKind, TaskImageRecord, TaskImageStatus, COMPONENT_FILE_GONE_CODE,
};

use crate::catalogue::CatalogueSnapshot;
use crate::orchestration::{OrchestrationError, TaskRecord};

use crate::automations::set_secret_problem;
use crate::controller_protocol::credentials::ControllerRecord;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::catalog_set::split_qualified;
use crate::domain::task_image_record::{publication_problems, record_problems};
use crate::environment::LaunchError;

/// The refusal of a controller's question about a catalogue that cannot be
/// read: it stops the task that asked, not the controller.
const CATALOGUE_UNREADABLE_CODE: &str = "catalogue_unreadable";

/// The refusal of a question that needs an approved catalogue.
fn no_catalogue(error: LaunchError) -> ProtocolError {
    ProtocolError::conflict(error.code(), error.to_string())
}

fn catalogue_unreadable(error: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::conflict(CATALOGUE_UNREADABLE_CODE, error.to_string())
}

impl ProtocolService {
    /// What a controller starts tasks from, all of it of the catalogue that
    /// is active now. Refused before the first approval, with the reason
    /// that a task then shows.
    ///
    /// For a task (`query.task`), the image and the runner's start
    /// manifests are of the runner runtime chosen for it
    /// ([`Self::task_runtime`]). Without one they are the owner's, and
    /// `set_start` adds the start manifests of every set runtime, so that
    /// the controller keeps the component copies of all of them. A task
    /// that is not known (archived and removed meanwhile) gets the owner's.
    pub fn active_runtime(&self, query: &ActiveRuntimeQuery) -> ProtocolResult<ActiveRuntime> {
        let catalogue = self.catalogue();
        let version = catalogue.approved().map_err(no_catalogue)?.id().clone();
        let profile = match &query.profile {
            Some(id) => catalogue.profile_text(id).map_err(catalogue_unreadable)?,
            None => None,
        };
        let runner = match &query.task {
            Some(task_id) => match self.control.task(task_id) {
                Ok(task) => self.task_runtime(&catalogue, &task),
                Err(OrchestrationError::TaskNotFound(_)) => RuntimeKey::owner(RuntimeKind::Runner),
                Err(error) => return Err(error.into()),
            },
            None => RuntimeKey::owner(RuntimeKind::Runner),
        };
        let start_of = |key: &RuntimeKey| -> ProtocolResult<_> {
            catalogue.start_manifests(key).map_err(catalogue_unreadable)
        };
        let mut start = BTreeMap::new();
        for key in [runner.clone(), RuntimeKey::owner(RuntimeKind::Automation)] {
            let manifests = start_of(&key)?;
            if !manifests.is_empty() {
                start.insert(key.kind(), manifests);
            }
        }
        let mut set_start: BTreeMap<String, BTreeMap<RuntimeKind, _>> = BTreeMap::new();
        if query.task.is_none() {
            let version = catalogue.approved().map_err(no_catalogue)?;
            for kind in [RuntimeKind::Runner, RuntimeKind::Automation] {
                for key in version.runtimes_with_image(kind) {
                    let Some(prefix) = key.set() else { continue };
                    let manifests = start_of(&key)?;
                    if !manifests.is_empty() {
                        let of_set = set_start.entry(prefix.to_string()).or_default();
                        of_set.insert(kind, manifests);
                    }
                }
            }
        }
        Ok(ActiveRuntime {
            version: Some(version),
            profile,
            image: catalogue.image(&runner),
            runtime: runner.set().map(str::to_string),
            start,
            set_start,
            // After the snapshot: what an activation meanwhile adds is kept
            // too.
            kept_images: self.launch.kept_images(),
        })
    }

    /// The runner runtime `task` runs in now: the one recorded at its
    /// creation while the catalogue has an image for it, else the owner's.
    pub(crate) fn task_runtime(
        &self,
        catalogue: &CatalogueSnapshot,
        task: &TaskRecord,
    ) -> RuntimeKey {
        catalogue.runtime_for(RuntimeKind::Runner, task.runtime.as_deref())
    }

    /// The catalog sets whose own runner runtime has an image in the active
    /// catalogue ([`SchedulingPolicy::set_task_images`]).
    ///
    /// [`SchedulingPolicy::set_task_images`]: crate::orchestration::SchedulingPolicy::set_task_images
    pub(crate) fn set_task_images(&self) -> BTreeSet<String> {
        let catalogue = self.catalogue();
        let Some(version) = catalogue.version() else {
            return BTreeSet::new();
        };
        let keys = version.runtimes_with_image(RuntimeKind::Runner);
        keys.iter()
            .filter_map(|key| key.set().map(str::to_string))
            .collect()
    }

    /// The component file or `start` script with the hash `sha256`, of the
    /// active version or of an earlier one that still has its files.
    pub fn component_file(&self, sha256: &str) -> ProtocolResult<Arc<[u8]>> {
        let active = self.catalogue().start_content(sha256);
        if let Some(content) = active.map_err(catalogue_unreadable)? {
            return Ok(content);
        }
        for earlier in self.launch.superseded_catalogues() {
            // Its files can go away while they are read: then they are gone.
            if let Ok(Some(content)) = earlier.start_content(sha256) {
                return Ok(content);
            }
        }
        Err(ProtocolError::conflict(
            COMPONENT_FILE_GONE_CODE,
            "no kept catalogue version has this component file",
        ))
    }

    /// The image record of `kind`, the target of the next one and whether the
    /// Docker of the controller that gives the target answers.
    pub fn task_image_status(&self, kind: RuntimeKind) -> ProtocolResult<TaskImageStatus> {
        let target = self.target_controller()?;
        Ok(TaskImageStatus {
            record: self.published_task_image(kind),
            docker_answers: target.as_ref().and_then(|record| record.docker_answers),
            target: target.and_then(|record| record.image_capability),
        })
    }

    /// The image record of `kind` that is active now; `None` when there is
    /// none.
    pub fn published_task_image(&self, kind: RuntimeKind) -> Option<PublishedTaskImage> {
        self.catalogue().image(&kind.into())
    }

    /// What image the controller of the instance runs, from its last
    /// heartbeat: the controller that holds (or last held) the lease. With
    /// no lease yet, the most recent report of a controller that is not
    /// revoked. `None` when that controller reported nothing (an older
    /// controller) or no controller exists.
    ///
    /// The server has one backend, so normally one controller reports. The
    /// lease holder wins because it is the one that starts tasks; another
    /// controller identity (a stand-by, a leftover) does not decide.
    pub fn task_image_target(&self) -> ProtocolResult<Option<ImageCapability>> {
        Ok(self
            .target_controller()?
            .and_then(|record| record.image_capability))
    }

    /// The controller whose report gives [`Self::task_image_target`].
    pub(super) fn target_controller(&self) -> ProtocolResult<Option<ControllerRecord>> {
        let holder = self.control.lease()?.map(|lease| lease.controller_id);
        let controllers = self.credentials.controllers()?;
        if let Some(holder) = holder {
            if let Some(record) = controllers
                .iter()
                .find(|record| record.controller_id == holder && record.revoked_at.is_none())
            {
                return Ok(Some(record.clone()));
            }
        }
        Ok(controllers
            .into_iter()
            .filter(|record| record.revoked_at.is_none() && record.image_capability.is_some())
            .max_by_key(|record| record.last_heartbeat_at))
    }

    /// Whether new tasks, starts and automatic resumes wait for the
    /// controller's Docker ([`QueueReason::DockerNotAnswering`]): the
    /// controller that holds the lease, the one that starts tasks, reported
    /// in its last heartbeat that its Docker does not answer. A controller
    /// that did not say (an older one, the process mode, Kubernetes) never
    /// holds anything. A store error is logged and holds nothing back.
    ///
    /// [`QueueReason::DockerNotAnswering`]: crate::orchestration::QueueReason::DockerNotAnswering
    pub(crate) fn controller_docker_down(&self) -> bool {
        let read = || -> ProtocolResult<Option<bool>> {
            let Some(lease) = self.control.lease()? else {
                return Ok(None);
            };
            Ok(self
                .credentials
                .controller(&lease.controller_id)?
                .and_then(|record| record.docker_answers))
        };
        match read() {
            Ok(answers) => docker_does_not_answer(answers),
            Err(error) => {
                tracing::warn!(%error, "scheduler: could not read the controller's Docker state");
                false
            }
        }
    }

    /// Whether all tasks wait for the first approval of a catalogue
    /// ([`QueueReason::CatalogueMissing`]).
    ///
    /// [`QueueReason::CatalogueMissing`]: crate::orchestration::QueueReason::CatalogueMissing
    pub(crate) fn catalogue_missing(&self) -> bool {
        self.catalogue().version().is_none()
    }

    /// Whether new tasks wait for a task image
    /// ([`QueueReason::TaskImageMissing`]): the controller runs images
    /// (`docker` or `registry`) and the active catalogue has none for the
    /// runner. A controller that reported nothing, or `none`, never makes a
    /// task wait.
    ///
    /// The one rule admission and its tests share. It runs under the
    /// schedule lock on every pass, so it looks for the record first: with
    /// one, nothing else is read. A store error is logged and
    /// holds nothing back: the controller then reports the missing image
    /// itself when it assembles.
    ///
    /// [`QueueReason::TaskImageMissing`]: crate::orchestration::QueueReason::TaskImageMissing
    pub(crate) fn task_image_missing(&self) -> bool {
        if self.published_task_image(RuntimeKind::Runner).is_some() {
            return false;
        }
        match self.task_image_target() {
            Ok(target) => target.is_some_and(|target| target.image_user().is_some()),
            Err(error) => {
                tracing::warn!(%error, "scheduler: could not read the image capability");
                false
            }
        }
    }
}

/// Why `record` may not become the image of the runtime `kind`.
/// `fetch_secrets` gives the names of the secrets that fetch the catalog
/// sets of the same catalogue, `None` when they cannot be told.
pub fn image_problems(
    kind: RuntimeKind,
    record: &TaskImageRecord,
    fetch_secrets: impl FnOnce() -> Option<BTreeSet<String>>,
) -> Vec<String> {
    let mut problems = record_problems(record);
    problems.extend(publication_problems(kind, record));
    if kind == RuntimeKind::Automation {
        problems.extend(fetch_secret_problems(record, fetch_secrets));
    }
    problems
}

/// The components of catalog sets in `record` that would take the secret
/// that fetches a set: the automations and the fetch of the sets share
/// one store of values. The rule of the automations of a set.
fn fetch_secret_problems(
    record: &TaskImageRecord,
    fetch_secrets: impl FnOnce() -> Option<BTreeSet<String>>,
) -> Vec<String> {
    let of_sets: Vec<_> = record
        .components
        .iter()
        .filter(|component| {
            split_qualified(&component.name).is_some() && !component.secrets.is_empty()
        })
        .collect();
    if of_sets.is_empty() {
        return Vec::new();
    }
    let fetch_secrets = fetch_secrets();
    of_sets
        .into_iter()
        .filter_map(|component| {
            set_secret_problem(
                &format!("the component '{}' of a catalog set", component.name),
                component.secrets.iter().map(|secret| secret.name.as_str()),
                fetch_secrets.as_ref(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::{DateTime, Duration, Utc};
    use narsor_protocol::controller::{
        HeartbeatRequest, ImageCapability, ImageUser, RuntimeKind, TaskImageStatus,
    };
    use serde_json::{json, Value};

    use super::image_problems;
    use crate::auth::pop;
    use crate::controller_protocol::service::test_launches::NoLaunches;
    use crate::controller_protocol::service::ProtocolService;
    use crate::orchestration::{Clock, ControlPlane};
    use crate::persistence::ServerStatePaths;

    #[derive(Debug)]
    struct ManualClock(Mutex<DateTime<Utc>>);

    impl Clock for ManualClock {
        fn now(&self) -> DateTime<Utc> {
            *self.0.lock().unwrap()
        }
    }

    const USER: ImageUser = ImageUser { uid: 1, gid: 1 };

    fn docker() -> Option<ImageCapability> {
        Some(ImageCapability::Docker {
            daemon_id: "daemon".into(),
            user: USER,
        })
    }

    fn registry() -> Option<ImageCapability> {
        Some(ImageCapability::Registry { user: USER })
    }

    /// One controller of a case: what it reported and whether it was
    /// revoked. Controllers report in order, a minute apart, so a later one
    /// has the more recent heartbeat.
    struct Reporter {
        capability: Option<ImageCapability>,
        docker_answers: Option<bool>,
        revoked: bool,
    }

    fn reporter(capability: Option<ImageCapability>, revoked: bool) -> Reporter {
        Reporter {
            capability,
            docker_answers: None,
            revoked,
        }
    }

    /// The status and the admission rule after `reporters` reported and
    /// the controller at `holder` (if any) took the lease.
    fn status_of(reporters: Vec<Reporter>, holder: Option<usize>) -> (TaskImageStatus, bool) {
        let root = std::env::temp_dir().join(format!("narsor-task-image-{}", uuid::Uuid::new_v4()));
        let clock = Arc::new(ManualClock(Mutex::new(Utc::now())));
        let control = ControlPlane::with_clock(ServerStatePaths::new(&root), clock.clone());
        let service = ProtocolService::new(control.clone(), Arc::new(NoLaunches::empty()));
        let credentials = service.credentials();
        let mut ids = Vec::new();
        for reporter in reporters {
            let (_, code) = credentials
                .create_enrollment(None, Duration::minutes(5))
                .unwrap();
            let request =
                pop::signed_enrollment_request(code.expose(), &pop::ControllerKey::generate());
            let id = credentials
                .redeem_enrollment(
                    &request.enrollment_code,
                    &request.public_key,
                    &request.proof,
                )
                .unwrap()
                .unwrap()
                .controller_id;
            *clock.0.lock().unwrap() += Duration::minutes(1);
            credentials
                .record_heartbeat_reporting(
                    &id,
                    HeartbeatRequest {
                        image_capability: reporter.capability,
                        docker_answers: reporter.docker_answers,
                        automation_worker: None,
                        ..HeartbeatRequest::default()
                    },
                )
                .unwrap();
            if reporter.revoked {
                credentials.revoke_controller(&id).unwrap();
            }
            ids.push(id);
        }
        if let Some(holder) = holder {
            control
                .acquire_lease(&ids[holder], Duration::minutes(5))
                .unwrap();
        }
        let answer = (
            service.task_image_status(RuntimeKind::Runner).unwrap(),
            service.task_image_missing(),
        );
        let _ = std::fs::remove_dir_all(&root);
        answer
    }

    #[test]
    fn the_target_comes_from_the_lease_holder_else_the_latest_live_report() {
        let cases = [
            (
                "the holder wins over a more recent report",
                vec![reporter(docker(), false), reporter(registry(), false)],
                Some(0),
                docker(),
            ),
            (
                "a holder that reported nothing decides: no target",
                vec![reporter(None, false), reporter(registry(), false)],
                Some(0),
                None,
            ),
            (
                "a revoked holder does not decide: the latest live report does",
                vec![
                    reporter(registry(), false),
                    reporter(docker(), true),
                    reporter(None, false),
                ],
                Some(1),
                registry(),
            ),
            (
                "no lease: the latest report of a controller that is not revoked",
                vec![
                    reporter(docker(), false),
                    reporter(registry(), false),
                    reporter(docker(), true),
                ],
                None,
                registry(),
            ),
            (
                "no lease and no report: no target",
                vec![reporter(None, false)],
                None,
                None,
            ),
        ];
        for (case, reporters, holder, expected) in cases {
            let needs_image = expected.is_some();

            let (status, missing) = status_of(reporters, holder);

            assert_eq!(status.target, expected, "{case}");
            // The catalogue has no image: tasks wait exactly when an image runs.
            assert_eq!(missing, needs_image, "{case}");
        }
    }

    /// An image may not have what a definition cannot say, and the
    /// automations' image may not hand the token that fetches a set to that
    /// set.
    #[test]
    fn an_image_with_a_forbidden_field_is_refused_with_the_reason() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let component = |name: &str, secret: Value| json!([{ "name": name, "script_hash": digest, "secrets": [secret] }]);
        let fetch = json!({ "name": "fetch-token", "env": "TOKEN" });
        let other = json!({ "name": "other", "env": "TOKEN" });
        let lower_case = json!({ "name": "t", "env": "token" });
        let tools = json!({ "gh": format!("ghcr.io/narsor/tools/gh@{digest}") });
        let registered = Some(["fetch-token".to_string()].into());
        let (runner, automation) = (RuntimeKind::Runner, RuntimeKind::Automation);
        let cases = [
            (runner, "tools", tools, Some("tools:")),
            (runner, "secrets", json!([other]), Some("secrets:")),
            (
                runner,
                "components",
                component("glab", lower_case.clone()),
                None,
            ),
            (
                automation,
                "components",
                component("glab", lower_case),
                Some("[A-Z_][A-Z0-9_]*"),
            ),
            (
                automation,
                "components",
                component("team/glab", fetch.clone()),
                Some("'fetch-token' is the fetch secret"),
            ),
            // The owner's own component may use it.
            (automation, "components", component("glab", fetch), None),
        ];
        let problems = |kind, field: &str, value: &Value, fetch_secrets| {
            let mut record = json!({
                "version": 1,
                "image": { "kind": "local", "id": digest, "daemon_id": "D" },
                "user": "1000:1000",
                "base": { "reference": "debian:trixie-slim" },
                "definition_hash": "ab".repeat(32),
            });
            record[field] = value.clone();
            image_problems(kind, &serde_json::from_value(record).unwrap(), || {
                fetch_secrets
            })
        };
        for (kind, field, value, refusal) in cases {
            let found = problems(kind, field, &value, registered.clone());
            match refusal {
                None => assert!(found.is_empty(), "{value}: {found:?}"),
                Some(reason) => assert!(
                    found.iter().any(|problem| problem.contains(reason)),
                    "{reason}: {found:?}"
                ),
            }
        }
        let unknown = problems(
            automation,
            "components",
            &component("team/glab", other),
            None,
        );
        assert!(unknown[0].contains("cannot be read"), "{unknown:?}");
    }

    /// Docker that does not answer keeps the controller's target: the
    /// status says so beside it, so a client refuses a build for that
    /// reason and not for a missing target (AE4).
    #[test]
    fn a_holder_whose_docker_does_not_answer_keeps_its_target_and_says_so() {
        let silent = Reporter {
            docker_answers: Some(false),
            ..reporter(docker(), false)
        };

        let (status, _) = status_of(vec![silent], Some(0));

        assert_eq!(status.target, docker());
        assert_eq!(status.docker_answers, Some(false));
    }
}
