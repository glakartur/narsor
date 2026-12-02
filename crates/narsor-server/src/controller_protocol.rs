//! HTTP bindings for controller and runner protocol routes.

pub mod http;
pub mod observer_http;

#[cfg(test)]
mod runner_http;
#[cfg(test)]
mod test_support;
