//! The last timeline a task's runner reported, kept next to the record in
//! two files of its own, so that a read of the record does not pay for it.
//!
//! ```text
//! {task}/steps.json            the step headers: one row per step, no ids
//! {task}/history-{n}.jsonl     the event links and the step ids, appended
//! ```
//!
//! The record names the history file and the length of its valid part
//! ([`StoredHistory`]); it stays the commit point. A report appends what is
//! new: the links above the highest stored one and, when they changed, the
//! ids of the steps. Only a report whose links do not extend the stored ones
//! (the runner relabelled an older event, or a new runner sent another
//! history) writes a new file `history-{n+1}.jsonl` in full; the old one is
//! deleted once the record names the new one. A runner report therefore
//! holds the task's lock for a time that does not grow with the history.
//!
//! What grows with each event, and what archive makes useless, is in the
//! history file: the event links, and the attempt, execution and session ids
//! of each step. The step headers grow only with the steps.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::Timeline;
use crate::persistence::atomic::{
    append_at, read_json, read_prefix, remove_file_if_exists, write_atomic, AppendError,
};
use crate::persistence::paths::{task_history_file_name as history_file_name, TASK_STEPS_FILE};
use crate::persistence::PersistenceError;
use narsor_protocol::api::EventLink;

/// The ids of one step: they point into the task's storage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct StepIds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action_execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attempts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resumed_harness_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness_session_id: Option<String>,
}

/// One line of a history file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum HistoryLine {
    /// Event links to add.
    Links(BTreeMap<u64, EventLink>),
    /// The ids of every step, in step order; replaces earlier ones.
    StepIds(Vec<StepIds>),
}

/// Where the record's timeline is: the history file of generation
/// `generation`, valid up to `length` bytes, and the digests of what it and
/// the step headers hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredHistory {
    /// The number of the current history file.
    pub generation: u64,
    /// The bytes of the history file the record vouches for. More bytes are
    /// an append that a crash left uncommitted.
    pub length: u64,
    /// The highest stored event link, `None` when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_link: Option<u64>,
    /// The digest of the stored event links, in order.
    pub links_digest: String,
    /// The digest of the stored step ids.
    pub step_ids_digest: String,
    /// The digest of the step headers in `steps.json`.
    pub steps_digest: String,
}

/// A reported timeline, split and digested before the task's lock is taken.
#[derive(Debug)]
pub(crate) struct PreparedTimeline {
    steps: Vec<u8>,
    steps_digest: String,
    step_ids_line: Vec<u8>,
    step_ids_digest: String,
    links: Vec<(u64, EventLink)>,
    /// `chain[i]` is the digest of `links[..=i]`.
    chain: Vec<[u8; 32]>,
}

/// The digest of no links.
const NO_LINKS: [u8; 32] = [0; 32];

impl PreparedTimeline {
    pub(crate) fn new(timeline: Timeline) -> Self {
        let (steps, ids, links) = split(timeline);
        // A timeline came from JSON and has only JSON-safe values.
        let steps = serde_json::to_vec_pretty(&steps).expect("step headers serialize");
        let step_ids_line = line(&HistoryLine::StepIds(ids));
        let links: Vec<_> = links.into_iter().collect();
        let mut chain = Vec::with_capacity(links.len());
        let mut previous = NO_LINKS;
        for (sequence, link) in &links {
            let mut hasher = Sha256::new();
            hasher.update(previous);
            hasher.update(sequence.to_le_bytes());
            hasher.update(serde_json::to_vec(link).expect("an event link serializes"));
            previous = hasher.finalize().into();
            chain.push(previous);
        }
        Self {
            steps_digest: hex(&Sha256::digest(&steps)),
            steps,
            step_ids_digest: hex(&Sha256::digest(&step_ids_line)),
            step_ids_line,
            links,
            chain,
        }
    }

    /// The digest of the whole timeline.
    pub(crate) fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(&self.steps_digest);
        hasher.update(&self.step_ids_digest);
        hasher.update(self.links_digest());
        hex(&hasher.finalize())
    }

    fn last_link(&self) -> Option<u64> {
        self.links.last().map(|(sequence, _)| *sequence)
    }

    fn links_digest(&self) -> String {
        hex(self.chain.last().unwrap_or(&NO_LINKS))
    }

    /// Whether the links of this report begin with exactly the links of
    /// `stored`, so that only the rest needs an append.
    fn extends(&self, stored: &StoredHistory) -> bool {
        let through = match stored.last_link {
            None => Some(&NO_LINKS),
            Some(last) => self
                .links
                .binary_search_by_key(&last, |(sequence, _)| *sequence)
                .ok()
                .map(|index| &self.chain[index]),
        };
        through.is_some_and(|digest| hex(digest) == stored.links_digest)
    }

    /// Writes the timeline into the task folder `dir`, as an append to the
    /// history of `previous` where it can. Returns what the record must name,
    /// and the generation of a history file the record no longer needs once
    /// it is committed.
    pub(crate) fn write(
        &self,
        dir: &Path,
        previous: Option<&StoredHistory>,
    ) -> Result<(StoredHistory, Option<u64>), PersistenceError> {
        if let Some(previous) = previous.filter(|previous| self.extends(previous)) {
            let mut lines = Vec::new();
            let new_links: BTreeMap<_, _> = self
                .links
                .iter()
                .filter(|(sequence, _)| previous.last_link.is_none_or(|last| *sequence > last))
                .cloned()
                .collect();
            if !new_links.is_empty() {
                lines.extend(line(&HistoryLine::Links(new_links)));
            }
            if previous.step_ids_digest != self.step_ids_digest {
                lines.extend_from_slice(&self.step_ids_line);
            }
            let path = dir.join(history_file_name(previous.generation));
            let length = if lines.is_empty() {
                Ok(previous.length)
            } else {
                append_at(&path, previous.length, &lines)
            };
            match length {
                Ok(length) => {
                    if previous.steps_digest != self.steps_digest {
                        write_atomic(&dir.join(TASK_STEPS_FILE), &self.steps)?;
                    }
                    return Ok((self.stored(previous.generation, length), None));
                }
                // A lost append: the file no longer holds what the record
                // says, so it is written again in full.
                Err(AppendError::Short { .. }) => {}
                Err(AppendError::Persistence(PersistenceError::Io { source, .. }))
                    if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(AppendError::Persistence(error)) => return Err(error),
            }
        }
        let generation = previous.map_or(1, |previous| previous.generation + 1);
        let mut bytes = Vec::new();
        if !self.links.is_empty() {
            bytes.extend(line(&HistoryLine::Links(
                self.links.iter().cloned().collect(),
            )));
        }
        bytes.extend_from_slice(&self.step_ids_line);
        write_atomic(&dir.join(history_file_name(generation)), &bytes)?;
        if previous.is_none_or(|previous| previous.steps_digest != self.steps_digest) {
            write_atomic(&dir.join(TASK_STEPS_FILE), &self.steps)?;
        }
        Ok((
            self.stored(generation, bytes.len() as u64),
            previous.map(|previous| previous.generation),
        ))
    }

    fn stored(&self, generation: u64, length: u64) -> StoredHistory {
        StoredHistory {
            generation,
            length,
            last_link: self.last_link(),
            links_digest: self.links_digest(),
            step_ids_digest: self.step_ids_digest.clone(),
            steps_digest: self.steps_digest.clone(),
        }
    }
}

/// The step headers in the task folder `dir`; `None` when the file is gone.
pub(crate) fn read_steps(dir: &Path) -> Result<Option<Timeline>, PersistenceError> {
    match read_json(&dir.join(TASK_STEPS_FILE)) {
        Ok(steps) => Ok(Some(steps)),
        Err(PersistenceError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The whole timeline `stored` names in the task folder `dir`; `None` when
/// one of its files is gone, as after a full rewrite that a reader raced.
pub(crate) fn read_timeline(
    dir: &Path,
    stored: &StoredHistory,
) -> Result<Option<Timeline>, PersistenceError> {
    let path = dir.join(history_file_name(stored.generation));
    let Some(bytes) = read_prefix(&path, stored.length)? else {
        return Ok(None);
    };
    let Some(steps) = read_steps(dir)? else {
        return Ok(None);
    };
    let mut links = BTreeMap::new();
    let mut ids = Vec::new();
    for raw in bytes.split(|byte| *byte == b'\n') {
        if raw.is_empty() {
            continue;
        }
        let line: HistoryLine =
            serde_json::from_slice(raw).map_err(|source| PersistenceError::Deserialize {
                path: path.clone(),
                source,
            })?;
        match line {
            HistoryLine::Links(added) => links.extend(added),
            HistoryLine::StepIds(all) => ids = all,
        }
    }
    Ok(Some(merge(steps, ids, links)))
}

/// Deletes history file `generation` in `dir`, if it is there.
pub(crate) fn remove_history(dir: &Path, generation: u64) -> Result<(), PersistenceError> {
    remove_file_if_exists(&dir.join(history_file_name(generation))).map(drop)
}

/// Deletes the step headers in `dir`, if they are there.
pub(crate) fn remove_steps(dir: &Path) -> Result<(), PersistenceError> {
    remove_file_if_exists(&dir.join(TASK_STEPS_FILE)).map(drop)
}

/// `timeline` as its step headers, the ids of each step, and its links.
fn split(mut timeline: Timeline) -> (Timeline, Vec<StepIds>, BTreeMap<u64, EventLink>) {
    let links = std::mem::take(&mut timeline.links);
    let ids = timeline
        .positions
        .iter_mut()
        .map(|position| StepIds {
            action_execution_id: position.action_execution_id.take(),
            attempts: std::mem::take(&mut position.attempts),
            resumed_harness_session: position.resumed_harness_session.take(),
            harness_session_id: position.harness_session_id.take(),
        })
        .collect();
    (timeline, ids, links)
}

/// The timeline of [`split`] put back together. Steps without ids (the
/// headers were written for a report whose ids a crash lost) have none.
fn merge(mut steps: Timeline, ids: Vec<StepIds>, links: BTreeMap<u64, EventLink>) -> Timeline {
    for (position, ids) in steps.positions.iter_mut().zip(ids) {
        position.action_execution_id = ids.action_execution_id;
        position.attempts = ids.attempts;
        position.resumed_harness_session = ids.resumed_harness_session;
        position.harness_session_id = ids.harness_session_id;
    }
    steps.links = links;
    steps
}

/// `value` as one compact JSON line.
fn line(value: &HistoryLine) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).expect("a history line serializes");
    bytes.push(b'\n');
    bytes
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_timeline_merges_back_into_the_same_timeline() {
        let positions = [0, 1].map(|step| {
            serde_json::json!({
                "label": format!("step-{step} #1"),
                "state_id": format!("step-{step}"),
                "visit": 1,
                "action_execution_id": format!("act-{step}"),
                "action_type": "agent",
                "status": "succeeded",
                "started_at": "2026-12-03T10:00:00Z",
                "ended_at": "2026-12-03T10:05:00Z",
                "error": null,
                "resumed_harness_session": format!("resumed-{step}"),
                "harness_session_interrupted": false,
                "retry_pending": false,
                "conversation": { "state": "recorded" },
                "attempts": [format!("act-{step}"), format!("retry-{step}")],
                "harness_session_id": format!("session-{step}"),
            })
        });
        let timeline: Timeline = serde_json::from_value(serde_json::json!({
            "positions": positions,
            "links": { "3": { "link": "position", "value": "step-0 #1" } },
            "default_position": "step-1 #1",
        }))
        .unwrap();

        let (steps, ids, links) = split(timeline.clone());

        assert!(steps.links.is_empty());
        assert!(steps
            .positions
            .iter()
            .all(|step| step.attempt_ids().is_empty()
                && step.harness_session_id.is_none()
                && step.resumed_harness_session.is_none()));
        assert_eq!(merge(steps, ids, links), timeline);
    }
}
