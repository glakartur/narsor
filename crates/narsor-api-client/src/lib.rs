//! HTTP/SSE client transport and sibling-server discovery.

pub mod task_image;

pub mod config {
    pub use narsor_shared::config::*;
}

pub mod controller_protocol {
    pub use narsor_protocol::api::{
        ConductorChatResponse, ConductorStateResponse, PendingInvocationView, QueuedRequestView,
    };
    pub use narsor_protocol::controller::*;
}

pub mod api {
    mod client;
    pub mod connect;
    mod discovery;
    pub mod dto;
    pub mod launch;
    pub mod login;
    pub mod token;

    pub use client::{
        error_kind, reconnect_delay, ApiClient, BranchRead, BranchSource, CallFailure,
        CatalogueWriteError, FailureObserver, ForwardAuth, UsageRead, UsageSource,
    };
    pub use connect::{connect, resolve_server, ServerOrigin, ServerTarget};
    pub use discovery::{ensure_daemon_running, DiscoveryError};
    pub use narsor_protocol::api::*;
    pub use narsor_shared::api_error::ClientError;
    pub use token::TokenSource;
}
