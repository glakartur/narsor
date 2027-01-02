//! HTTP bindings for controller and runner protocol routes.

pub mod egress_filter_http;
pub mod http;
pub mod observer_http;

#[cfg(test)]
mod runner_http;
mod secrets_http;
#[cfg(test)]
mod task_egress_http;
#[cfg(test)]
pub(crate) mod test_support;
