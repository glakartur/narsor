//! Authentication rules shared by `narsor-server` and `narsor-gateway`:
//! OIDC access-token verification ([`oidc`]) and the TLS-terminating
//! proxy rule ([`proxy`]). Both components check tokens and proxies with
//! this one code, so an instance and its gateway never disagree on who is
//! who.

pub mod oidc;
pub mod proxy;
#[cfg(feature = "test-support")]
pub mod testing;
