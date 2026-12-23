//! The runtime side of catalogue automations: the shell scripts of the
//! automations of a queue poll a source (Jira, GitHub, GitLab) on the
//! queue's schedule and create tasks or answer the decision gates of the
//! queue through `narsor-cli`. What a queue or an automation does is a
//! catalogue file ([`crate::automations`]); this module keeps what happens
//! at run time.
//!
//! * [`model`] — the runtime record of a (queue, automation) pair (with its
//!   run in progress), the execution errors of runs, the entries of
//!   queues, and the schedule and task-creation types the catalogue uses;
//! * [`schedule_expr`] — five-field cron expressions of schedules;
//! * [`store`] — the file layout under
//!   `{state}/observer-queues/`, and its locks;
//! * [`contract`] — what a script reads on stdin and must print on stdout.
//!
//! The control plane owns the schedule and the effect routes; the worker
//! only runs scripts. Neither lives here: this module is plain data and its
//! durable storage.

pub mod contract;
pub mod model;
pub use narsor_catalog::automations::schedule_expr;
pub mod store;

pub use contract::{
    parse_script_output, ContractError, ScriptChoice, ScriptEntry, ScriptExit, ScriptInput,
    ScriptOutput, ScriptVariable, ENTRY_DONE_EXIT_CODE, MAX_SCRIPT_OUTPUT_BYTES,
    SCRIPT_CONTRACT_VERSION,
};
pub use model::*;
pub use narsor_catalog::automations::definition::*;
pub use schedule_expr::{CronSchedule, MAX_CRON_LEN};
pub use store::{
    AutomationLock, EntryScan, EntryWrite, ObserverStore, QueueEntriesLock, KEPT_RUN_FAILURES,
};
