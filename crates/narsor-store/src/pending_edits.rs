//! Variable edits queued while a pass runs:
//! `{internal}/conductor/{execution_id}/pending-edits.json`.
//!
//! The conductor may change a variable while a step runs. The step must not
//! see the new value, and only the pass that holds the claim writes
//! `state.json`. So the edit waits here, in the internal part of the storage.
//! The pass merges the file at its next step boundary, before the next state
//! reads the context, and removes it in the same save. Start-up merges a
//! file that a stopped runner left behind before the first pass.
//!
//! ```json
//! { "version": 1, "variables": { "mode": "careful" } }
//! ```

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The version of `pending-edits.json` this binary writes and reads.
pub const PENDING_EDITS_VERSION: u32 = 1;

/// The largest `pending-edits.json` the engine reads, in bytes.
pub const MAX_PENDING_EDITS_BYTES: u64 = 256 * 1024;

/// The content of `pending-edits.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingEdits {
    /// The format of the file; see [`PENDING_EDITS_VERSION`].
    pub version: u32,
    /// The new values, by declared variable name. A later edit of the same
    /// variable replaces an earlier one.
    #[serde(default)]
    pub variables: Map<String, Value>,
}

impl PendingEdits {
    /// Edits of the current version.
    pub fn new(variables: Map<String, Value>) -> Self {
        Self {
            version: PENDING_EDITS_VERSION,
            variables,
        }
    }
}
