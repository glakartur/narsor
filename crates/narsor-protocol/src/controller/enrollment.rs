//! Controller enrollment, key rotation, heartbeat and runner credential DTOs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::controller::{ImageCapability, LeaseView};
use crate::identifier::TaskId;

/// A controller's protocol-visible identity after enrollment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollResponse {
    pub controller_id: String,
    pub protocol_version: u32,
}

/// Proof-of-possession body for controller enrollment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollRequest {
    pub enrollment_code: String,
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub proof: String,
}

/// Request to replace a controller's public key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RotateKeyRequest {
    pub public_key: String,
    pub proof: String,
}

/// Controller identity after key rotation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RotateKeyResponse {
    pub controller_id: String,
    pub rotated_at: DateTime<Utc>,
}

/// `POST /controller/v1/heartbeat` body. Every field is optional and unknown
/// fields are ignored, so controllers of any version can send it; a
/// controller older than a field sends an empty object.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatRequest {
    /// What task image the controller can run. The server keeps the last
    /// report of each controller: it is the publication target of
    /// `GET /control/v1/task-image` and decides whether new tasks wait for a
    /// published image. `None` from a controller that does not report it;
    /// such a controller never makes a task wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_capability: Option<ImageCapability>,
}

/// The longest Docker daemon id a heartbeat may report.
const DAEMON_ID_MAX: usize = 128;

impl HeartbeatRequest {
    /// Why the server must not store this report, or `None` when it may.
    ///
    /// The server keeps the reported daemon id and gives it to clients, so
    /// it must look like what `docker info` prints: letters, digits, `:`,
    /// `-` and `_`, at most 128 characters.
    pub fn problem(&self) -> Option<String> {
        let Some(ImageCapability::Docker { daemon_id, .. }) = &self.image_capability else {
            return None;
        };
        let valid = !daemon_id.is_empty()
            && daemon_id.len() <= DAEMON_ID_MAX
            && daemon_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_'));
        (!valid).then(|| {
            format!(
                "the reported Docker daemon id must be 1 to {DAEMON_ID_MAX} letters, digits, \
                 ':', '-' or '_'"
            )
        })
    }
}

/// Controller heartbeat response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatResponse {
    pub controller_id: String,
    pub server_time: DateTime<Utc>,
    pub lease: Option<LeaseView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerCredentialRequest {
    pub lease_epoch: u64,
    pub generation: u64,
    pub incarnation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerCredentialResponse {
    pub task_id: TaskId,
    pub generation: u64,
    pub incarnation: String,
    pub credential: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerRenewResponse {
    pub expires_at: DateTime<Utc>,
}

/// Request to create a one-time controller enrollment code.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateEnrollmentRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

/// One-time controller enrollment code.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollmentResponse {
    pub enrollment_code: String,
    pub expires_at: DateTime<Utc>,
}

/// Controller identity details without its credential.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControllerView {
    pub controller_id: String,
    pub name: Option<String>,
    pub enrolled_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub holds_lease: bool,
}

/// All controller identities visible to an owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControllerListResponse {
    pub controllers: Vec<ControllerView>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::ImageUser;

    fn docker(daemon_id: &str) -> HeartbeatRequest {
        HeartbeatRequest {
            image_capability: Some(ImageCapability::Docker {
                daemon_id: daemon_id.to_string(),
                user: ImageUser {
                    uid: 1000,
                    gid: 1000,
                },
            }),
        }
    }

    /// The server stores and shows the reported daemon id, so only ids in
    /// the shape `docker info` prints are accepted.
    #[test]
    fn a_heartbeat_reports_only_a_daemon_id_shaped_like_dockers() {
        for valid in ["ABCD:EFGH:IJKL", "4b1e9b1c-23f0-4d2a-9a51-0c7e0f1d2a3b"] {
            assert_eq!(docker(valid).problem(), None, "{valid}");
        }
        for invalid in ["", "id with spaces", "id\nnewline", &"A".repeat(129)] {
            assert!(docker(invalid).problem().is_some(), "{invalid:?}");
        }
        assert_eq!(HeartbeatRequest::default().problem(), None);
    }
}
