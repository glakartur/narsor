//! When a task runs: admission, the limit of concurrent tasks, automatic
//! resume and slot release.

mod auto_resume;
mod concurrency;
mod harness_usage;
mod limit_stop;
mod slot_release;
mod usage_resume;

pub use auto_resume::AutoResumePass;
pub(crate) use harness_usage::HarnessUsages;
pub use slot_release::{SlotReleasePass, SlotReleaseTimings};
pub use usage_resume::UsageResumePass;
