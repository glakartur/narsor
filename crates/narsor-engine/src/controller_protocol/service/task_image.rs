//! The published task image (KTD1–KTD3, KTD10): the record a client
//! publishes after a build, the publication target the controllers'
//! capability reports give, and the admission rule that holds new tasks
//! while their controller needs an image and none is published.
//!
//! The record is one file, `{state}/narsor-server/task-image.json`,
//! written atomically. Only this daemon writes it (the instance lock keeps a
//! second one away), so an in-process lock makes the generation check and
//! the write one step.

use narsor_protocol::controller::{
    docker_does_not_answer, ImageCapability, PublishTaskImageRequest, PublishedTaskImage,
    TaskImageStatus, TASK_IMAGE_GENERATION_CONFLICT_CODE, TASK_IMAGE_INVALID_CODE,
};

use crate::controller_protocol::credentials::ControllerRecord;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::task_image_record::record_problems;
use crate::orchestration::OrchestrationError;
use crate::persistence::{read_json, write_json_atomic};

impl ProtocolService {
    /// `GET /control/v1/task-image`: the published record, the
    /// publication target and whether the Docker of the controller that
    /// gives the target answers.
    pub fn task_image_status(&self) -> ProtocolResult<TaskImageStatus> {
        let target = self.target_controller()?;
        Ok(TaskImageStatus {
            record: self.published_task_image()?,
            docker_answers: target.as_ref().and_then(|record| record.docker_answers),
            target: target.and_then(|record| record.image_capability),
        })
    }

    /// The published record; `None` before the first publication.
    pub fn published_task_image(&self) -> ProtocolResult<Option<PublishedTaskImage>> {
        let path = self.control.store().paths().task_image_file();
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(read_json(&path).map_err(OrchestrationError::from)?))
    }

    /// `PUT /control/v1/task-image`: validates the record, checks that it
    /// was built against the stored generation (KTD10), stores it one
    /// generation higher and re-runs admission, so tasks that waited for an
    /// image start.
    pub fn publish_task_image(
        &self,
        request: PublishTaskImageRequest,
    ) -> ProtocolResult<PublishedTaskImage> {
        let problems = record_problems(&request.record);
        if !problems.is_empty() {
            return Err(ProtocolError::bad_request(
                TASK_IMAGE_INVALID_CODE,
                format!(
                    "the task image record is not valid: {}",
                    problems.join("; ")
                ),
            ));
        }
        let published = {
            let _lock = self
                .task_image_publication
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stored = self.published_task_image()?.map(|stored| stored.generation);
            if stored != request.expected_generation {
                return Err(ProtocolError::conflict(
                    TASK_IMAGE_GENERATION_CONFLICT_CODE,
                    generation_conflict(stored, request.expected_generation),
                ));
            }
            let published = PublishedTaskImage {
                generation: stored.map_or(1, |generation| generation + 1),
                published_at: self.control.now(),
                record: request.record,
            };
            write_json_atomic(&self.control.store().paths().task_image_file(), &published)
                .map_err(OrchestrationError::from)?;
            published
        };
        self.reschedule();
        Ok(published)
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

    /// Whether a record is published; it is not read.
    pub(super) fn task_image_published(&self) -> bool {
        self.control.store().paths().task_image_file().exists()
    }

    /// Whether new tasks wait for a published task image
    /// ([`QueueReason::TaskImageMissing`]): the controller runs images
    /// (`docker` or `registry`) and no record is published. A controller
    /// that reported nothing, or `none`, never makes a task wait.
    ///
    /// The one rule admission and its tests share. It runs under the
    /// schedule lock on every pass, so it looks for the record first: once
    /// one is published, nothing else is read. A store error is logged and
    /// holds nothing back: the controller then reports the missing image
    /// itself when it assembles.
    ///
    /// [`QueueReason::TaskImageMissing`]: crate::orchestration::QueueReason::TaskImageMissing
    pub(crate) fn task_image_missing(&self) -> bool {
        if self.task_image_published() {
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

/// Why a publication based on `expected` does not replace `stored`.
fn generation_conflict(stored: Option<u64>, expected: Option<u64>) -> String {
    let describe = |generation: Option<u64>| {
        generation.map_or_else(
            || "no published record".to_string(),
            |generation| format!("generation {generation}"),
        )
    };
    format!(
        "the task image changed since this build: it was based on {}, the server has {}; \
         check again and build from the current record",
        describe(expected),
        describe(stored)
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::{DateTime, Duration, Utc};
    use narsor_protocol::controller::{
        HeartbeatRequest, ImageCapability, ImageUser, TaskImageStatus,
    };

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
        let service = ProtocolService::new(control.clone(), Arc::new(NoLaunches::default()));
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
            service.task_image_status().unwrap(),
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
            // Nothing is published: tasks wait exactly when an image runs.
            assert_eq!(missing, needs_image, "{case}");
        }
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
