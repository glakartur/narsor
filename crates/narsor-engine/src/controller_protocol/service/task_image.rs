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
    ImageCapability, PublishTaskImageRequest, PublishedTaskImage, TaskImageStatus,
    TASK_IMAGE_GENERATION_CONFLICT_CODE, TASK_IMAGE_INVALID_CODE,
};

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::task_image_record::record_problems;
use crate::orchestration::OrchestrationError;
use crate::persistence::{read_json, write_json_atomic};

impl ProtocolService {
    /// `GET /control/v1/task-image`: the published record and the
    /// publication target.
    pub fn task_image_status(&self) -> ProtocolResult<TaskImageStatus> {
        Ok(TaskImageStatus {
            record: self.published_task_image()?,
            target: self.task_image_target()?,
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
        let holder = self.control.lease()?.map(|lease| lease.controller_id);
        let controllers = self.credentials.controllers()?;
        if let Some(holder) = holder {
            if let Some(record) = controllers
                .iter()
                .find(|record| record.controller_id == holder && record.revoked_at.is_none())
            {
                return Ok(record.image_capability.clone());
            }
        }
        Ok(controllers
            .into_iter()
            .filter(|record| record.revoked_at.is_none() && record.image_capability.is_some())
            .max_by_key(|record| record.last_heartbeat_at)
            .and_then(|record| record.image_capability))
    }

    /// Whether new tasks wait for a published task image
    /// ([`QueueReason::TaskImageMissing`]): the controller runs images
    /// (`docker` or `registry`) and no record is published. A controller
    /// that reported nothing, or `none`, never makes a task wait.
    ///
    /// The one rule admission and its tests share. A store error is logged
    /// and holds nothing back: the controller then reports the missing
    /// image itself when it assembles.
    ///
    /// [`QueueReason::TaskImageMissing`]: crate::orchestration::QueueReason::TaskImageMissing
    pub(crate) fn task_image_missing(&self) -> bool {
        let needs_image = match self.task_image_target() {
            Ok(target) => matches!(
                target,
                Some(ImageCapability::Docker { .. } | ImageCapability::Registry { .. })
            ),
            Err(error) => {
                tracing::warn!(%error, "scheduler: could not read the image capability");
                false
            }
        };
        if !needs_image {
            return false;
        }
        match self.published_task_image() {
            Ok(record) => record.is_none(),
            Err(error) => {
                tracing::warn!(%error, "scheduler: could not read the published task image");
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
