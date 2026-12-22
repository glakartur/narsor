//! The standalone controller process: `narsor-controller kubernetes` and
//! `narsor-controller local`.

pub mod controller;
pub mod kubernetes;
pub mod local;
pub mod ssh_host_keys;
