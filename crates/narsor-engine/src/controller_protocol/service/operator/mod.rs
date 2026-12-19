//! What the owner sends to a task's runner: human input and operator commands.

mod commands;
mod input;

#[cfg(test)]
pub(crate) use commands::{check_conductor_command, check_override_state, check_step_choice};
pub(crate) use commands::{check_thread_id, refuse_unrunnable};
pub(crate) use input::protocol_delivery;
