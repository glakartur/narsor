//! `narsor-gateway`: the one entry of a multi-user platform. It routes
//! `/u/<user>/…` to the instance of `<user>`, counts its client connections,
//! puts an idle instance to sleep (its Deployments scaled to 0) and wakes it
//! for its owner or shortly before its next timer.
//!
//! * [`settings`] — the command line and its checks;
//! * [`route`] — which instance a path belongs to;
//! * [`decision`] — whether an instance sleeps, wakes or is repaired.

pub mod decision;
pub mod route;
pub mod settings;
