//! `narsor-admin`: the platform administrator's tool. It adds, lists and
//! removes Narsor instances on a Kubernetes cluster and upgrades the
//! fleet, through the `helm` and `kubectl` command-line tools.

pub mod cluster;
pub mod commands;
pub mod config;
pub mod error;
pub mod images;
pub mod names;
pub mod output;
pub mod probe_pod;
pub mod secrets;
pub mod task_pod;
pub mod values;

pub use error::{AdminError, Result};
