//! `narsor-egress-filter`: the egress filter of a Kubernetes task Pod.
//!
//! One binary with two roles. `init` runs in the `egress-init` init
//! container: [`nft`] renders the nftables ruleset that sends the task's TCP
//! and DNS to the filter and drops the rest of its egress, and [`init`]
//! applies it. `run` is the `egress-filter` sidecar ([`sidecar`]): it judges
//! each attempt of the task with [`policy`], a pure decision core apart from
//! the inputs that build the attempts ([`transparent`] for TCP, [`dns`] for
//! name queries), so that another input can use it unchanged. It reads the
//! allowlist from a mounted file ([`allowlist_file`]) and reports blocked
//! attempts to the Narsor server ([`report`]).

pub mod allowlist_file;
pub mod dns;
pub mod filter;
pub mod http_host;
pub mod init;
pub mod nft;
pub mod policy;
pub mod report;
pub mod resolved;
pub mod sidecar;
pub mod tls_sni;
pub mod transparent;

#[cfg(test)]
pub(crate) mod test_support;
