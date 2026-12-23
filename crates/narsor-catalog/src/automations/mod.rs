//! Automations and queues of the catalogue (R1–R7).
//!
//! ```text
//! {catalog}/automations/{name}/automation.yaml   -- description, params, secrets
//! {catalog}/automations/{name}/check.sh          -- required
//! {catalog}/automations/{name}/in.sh             -- optional, runs on entry
//! {catalog}/automations/{name}/out.sh            -- optional, runs on exit
//! {catalog}/queues/{name}.yaml                   -- automations, mode, schedule
//! ```
//!
//! * [`catalog`] — reads and validates these files, with one problem per
//!   bad file, and reads a script's text when a run is claimed.
//!
//! Like the environment catalogue, nothing is cached: every load reads the
//! directories, so a change applies to the next run.
//!
//! * [`definition`] — the schedule, secret and key types these files use,
//!   which the scheduler of the engine uses too;
//! * [`schedule_expr`] — five-field cron expressions of schedules.

pub mod catalog;
pub mod definition;
pub mod schedule_expr;

pub use catalog::{
    pair_definition_digest, Automation, AutomationCatalog, AutomationCatalogError,
    AutomationCatalogLoad, AutomationScript, CatalogProblem, HookPhase, Queue, AUTOMATION_FILE,
};
pub use catalog::{problem_names_queue, problem_queue_name, queue_file, set_secret_problem};
pub use definition::*;
pub use narsor_protocol::controller::ObserverMode;
pub use schedule_expr::{CronSchedule, MAX_CRON_LEN};
