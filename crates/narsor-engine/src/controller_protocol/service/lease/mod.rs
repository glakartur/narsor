//! The server's one lease a controller holds while it runs the tasks.

mod grant;

pub(crate) use grant::{bounded_ttl, lease_token, lease_view};
