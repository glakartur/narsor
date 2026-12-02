//! The long-poll channel to controllers and runners: commands, reports,
//! sessions and the runner's own reads.

mod admission;
mod controller_commands;
#[cfg(test)]
mod heartbeat_tests;
mod long_poll;
mod reports;
mod runner_poll;
mod sessions;

pub(super) use admission::RunnerAdmission;
pub(super) use controller_commands::Deliveries;
