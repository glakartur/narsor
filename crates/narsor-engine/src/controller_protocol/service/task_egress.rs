//! The task egress allowlist of the instance: the owner's settings, and the
//! effective allowlist that task Pods get.
//!
//! The owner turns the filter on and off and keeps own entries, stored on
//! the server ([`TaskEgressStore`]). The sets of the active catalogue
//! version bring entries of their own, which change only with an approval.
//! The effective allowlist is the union of both. The platform
//! administrator can make the filter required; the owner then cannot turn
//! it off.

use narsor_catalog::digest::sha256_hex;
use narsor_protocol::controller::{
    EgressAppliesTo, EgressEntryForm, SetEgressEntry, SetTaskEgressRequest, TaskEgressView,
    INVALID_EGRESS_ENTRY, TASK_EGRESS_REQUIRED, TASK_EGRESS_REVISION_CONFLICT,
};
use tokio::sync::watch;

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::task_egress::EgressEntry;
use crate::persistence::{TaskEgressError, TaskEgressSettings};

/// The allowlist that task Pods get: the owner's entries and the entries
/// of the sets of the active catalogue version, without repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveEgressAllowlist {
    /// The owner's entries first, then the set entries by set prefix.
    pub entries: Vec<EgressEntry>,
    /// A digest of `entries`: it changes exactly when the entries change,
    /// whichever source changed them.
    pub revision: String,
}

impl ProtocolService {
    /// The settings as the owner sees them.
    pub fn task_egress_view(&self) -> ProtocolResult<TaskEgressView> {
        let settings = self.task_egress.settings().map_err(store_error)?;
        self.view_of(settings)
    }

    /// Replaces the owner's settings. Refused, with nothing changed: an
    /// entry that breaks the rules (`400 invalid_egress_entry`, naming the
    /// entry), turning off a required filter (`409 task_egress_required`),
    /// and a change based on a stale revision (`409 revision_conflict`).
    pub fn set_task_egress(&self, request: SetTaskEgressRequest) -> ProtocolResult<TaskEgressView> {
        let entries = request
            .own_entries
            .into_iter()
            .enumerate()
            .map(|(index, form)| checked_entry(index, form))
            .collect::<ProtocolResult<Vec<_>>>()?;
        if self.task_egress_required && !request.enabled {
            return Err(ProtocolError::conflict(
                TASK_EGRESS_REQUIRED,
                "the platform administrator made the task egress filter required: it cannot \
                 be turned off",
            ));
        }
        let before = request.revision;
        let settings = self
            .task_egress
            .replace(before, request.enabled, entries)
            .map_err(|error| match error {
                TaskEgressError::RevisionConflict { .. } => ProtocolError::conflict(
                    TASK_EGRESS_REVISION_CONFLICT,
                    format!("{error}: read the settings again and repeat the change"),
                ),
                error => store_error(error),
            })?;
        if settings.revision != before {
            self.notify_task_egress_change();
        }
        self.view_of(settings)
    }

    /// Whether the platform administrator made the filter required.
    pub fn task_egress_required(&self) -> bool {
        self.task_egress_required
    }

    /// Whether task Pods created now get the filter: required, or turned on
    /// by the owner.
    pub fn task_egress_effective_enabled(&self) -> ProtocolResult<bool> {
        if self.task_egress_required {
            return Ok(true);
        }
        Ok(self.task_egress.settings().map_err(store_error)?.enabled)
    }

    /// The allowlist that task Pods get now, with its revision.
    pub fn task_egress_allowlist(&self) -> ProtocolResult<EffectiveEgressAllowlist> {
        let settings = self.task_egress.settings().map_err(store_error)?;
        let mut entries: Vec<EgressEntry> = Vec::new();
        let set_entries = self.catalogue().set_egress_entries();
        for entry in settings
            .own_entries
            .into_iter()
            .chain(set_entries.into_iter().map(|(_, entry)| entry))
        {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        let revision = sha256_hex(
            &serde_json::to_vec(&entries)
                .map_err(|error| ProtocolError::Internal(error.to_string()))?,
        );
        Ok(EffectiveEgressAllowlist { entries, revision })
    }

    /// Sees every change of what the effective allowlist is made of: an
    /// accepted change of the owner's settings and an activation of a
    /// catalogue version. The value only counts the changes; read
    /// [`Self::task_egress_allowlist`] for the entries and their revision.
    pub fn task_egress_changes(&self) -> watch::Receiver<u64> {
        self.task_egress_changes.subscribe()
    }

    /// Tells the watchers of [`Self::task_egress_changes`] that the
    /// allowlist may have changed. The catalogue routes call it after an
    /// activation.
    pub fn notify_task_egress_change(&self) {
        self.task_egress_changes
            .send_modify(|changes| *changes = changes.wrapping_add(1));
    }

    fn view_of(&self, settings: TaskEgressSettings) -> ProtocolResult<TaskEgressView> {
        let applies_to = EgressAppliesTo::of(self.task_image_target()?.as_ref());
        let set_entries = self
            .catalogue()
            .set_egress_entries()
            .into_iter()
            .map(|(set, entry)| SetEgressEntry {
                set,
                entry: entry.into(),
            })
            .collect();
        Ok(TaskEgressView {
            enabled: settings.enabled,
            required: self.task_egress_required,
            effective_enabled: self.task_egress_required || settings.enabled,
            applies_to,
            own_entries: settings
                .own_entries
                .into_iter()
                .map(EgressEntryForm::from)
                .collect(),
            set_entries,
            revision: settings.revision,
        })
    }
}

/// The entry of `form`, the `index`th of a change, when it keeps the rules.
fn checked_entry(index: usize, form: EgressEntryForm) -> ProtocolResult<EgressEntry> {
    let invalid = |message: String| ProtocolError::bad_request(INVALID_EGRESS_ENTRY, message);
    let entry = EgressEntry::try_from(form)
        .map_err(|problem| invalid(format!("entry {}: {problem}", index + 1)))?;
    let problems = entry.problems();
    if problems.is_empty() {
        Ok(entry)
    } else {
        Err(invalid(problems.join("; ")))
    }
}

fn store_error(error: TaskEgressError) -> ProtocolError {
    ProtocolError::Store(error.to_string())
}
