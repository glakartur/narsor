//! The one approval that runs in this program (S5).

use std::collections::VecDeque;
use std::sync::Mutex;

use narsor_protocol::controller::CatalogueVersionId;
use serde::Serialize;
use tokio::sync::watch;

use crate::images::CancelToken;
use crate::overview::ProblemView;
use crate::shown::Shown;

/// How many lines of the output are kept.
const OUTPUT_LINES: usize = 200;

/// Where an approval is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStep {
    /// Reads versions, builds and pushes images.
    Images,
    /// Sends the version. It cannot be cancelled any more.
    Sending,
    Finished,
}

/// An approval as a client shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobView {
    pub step: JobStep,
    /// The end of the output.
    pub output: VecDeque<Shown>,
    /// How many lines the output has had, with those that `output` dropped:
    /// a client that prints each line once finds the new ones with it.
    pub output_lines: u64,
    pub can_cancel: bool,
    /// Set with [`JobStep::Finished`].
    pub result: Option<JobResult>,
}

/// How an approval ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum JobResult {
    /// The version is active.
    Approved { version: CatalogueVersionId },
    /// The version was active, and a newer one is by now.
    Superseded {
        version: CatalogueVersionId,
        active: CatalogueVersionId,
    },
    /// Nothing was sent, and nothing is kept.
    Cancelled,
    /// The previous version stays active.
    Failed {
        message: Shown,
        problems: Vec<ProblemView>,
        /// The finished version is kept and can be sent again.
        is_kept: bool,
    },
}

/// The running or the last approval.
pub(crate) struct Job {
    pub cancel: CancelToken,
    view: watch::Sender<JobView>,
}

impl Job {
    pub fn new() -> Self {
        Self {
            cancel: CancelToken::default(),
            view: watch::Sender::new(JobView {
                step: JobStep::Images,
                output: VecDeque::new(),
                output_lines: 0,
                can_cancel: true,
                result: None,
            }),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<JobView> {
        self.view.subscribe()
    }

    pub fn view(&self) -> JobView {
        self.view.borrow().clone()
    }

    pub fn is_running(&self) -> bool {
        self.view.borrow().result.is_none()
    }

    pub fn print(&self, line: &str) {
        self.view.send_modify(|view| {
            if view.output.len() == OUTPUT_LINES {
                view.output.pop_front();
            }
            view.output.push_back(Shown::line(line));
            view.output_lines += 1;
        });
    }

    pub fn sending(&self) {
        self.view.send_modify(|view| {
            view.step = JobStep::Sending;
            view.can_cancel = false;
        });
    }

    pub fn finish(&self, result: JobResult) {
        self.view.send_modify(|view| {
            view.step = JobStep::Finished;
            view.can_cancel = false;
            view.result = Some(result);
        });
    }
}

/// The place of the one job of a client.
pub(crate) type JobSlot = Mutex<Option<std::sync::Arc<Job>>>;
