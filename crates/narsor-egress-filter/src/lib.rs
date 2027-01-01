//! `narsor-egress-filter`: the egress filter of a Kubernetes task Pod.
//!
//! One binary with two roles. `init` runs in the `egress-init` init
//! container: [`nft`] renders the nftables ruleset that sends the task's TCP
//! and DNS to the filter and drops the rest of its egress, and [`init`]
//! applies it. The sidecar role judges each attempt of the task with
//! [`policy`], a pure decision core apart from the input that builds the
//! attempts, so that another input can use it unchanged.

pub mod init;
pub mod nft;
pub mod policy;
pub mod resolved;
