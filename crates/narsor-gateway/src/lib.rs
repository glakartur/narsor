//! `narsor-gateway`: the one entry of a multi-user platform. It routes
//! `/u/<user>/…` to the instance of `<user>`, counts its client connections,
//! puts an idle instance to sleep (its Deployments scaled to 0) and wakes it
//! for its owner or shortly before its next timer.
//!
//! The Deployments and the ConfigMap `narsor-gateway-state` of each instance
//! are the truth; memory holds only counters, the last request time and the
//! transitions in progress, so a restarted gateway rebuilds everything. Only
//! the logins in progress are lost with it.
//!
//! * [`settings`] — the command line and its checks;
//! * [`route`] — which instance a path belongs to;
//! * [`login`] — the login host, a confidential client of the provider;
//! * [`decision`] — whether an instance sleeps, wakes or is repaired;
//! * [`kube`] — the few Kubernetes calls, and an in-memory cluster;
//! * [`instance_api`] — the instance server's internal routes;
//! * [`fleet`] — what the gateway remembers per instance;
//! * [`supervisor`] — the periodic pass and the wake.

pub mod decision;
pub mod fleet;
pub mod instance_api;
pub mod kube;
pub mod login;
pub mod proxy;
pub mod route;
pub mod settings;
pub mod supervisor;
pub mod wake_gate;
