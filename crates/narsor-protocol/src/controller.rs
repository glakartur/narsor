//! Shared controller protocol values that do not depend on service internals.

mod catalogue;
mod conductor;
mod control_plane;
mod enrollment;
mod lease;
mod observer;
mod relay;
mod repository;
mod runner;
mod secrets;
mod task;
mod task_egress;
mod task_image;
mod usage;
mod workflow;

pub use catalogue::*;
pub use conductor::*;
pub use control_plane::*;
pub use enrollment::*;
pub use lease::*;
pub use observer::*;
pub use relay::*;
pub use repository::*;
pub use runner::*;
pub use secrets::*;
pub use task::*;
pub use task_egress::*;
pub use task_image::*;
pub use usage::*;
pub use workflow::*;

#[cfg(test)]
mod tests;
