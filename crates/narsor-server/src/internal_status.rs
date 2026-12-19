//! `GET /internal/v1/bootstrap-status`: the claim code while the instance is
//! unclaimed and the state of its bootstrap controller, for `narsor-admin`.
//!
//! Served only on the internal listener, behind the gateway secret
//! ([`crate::gateway_secret`]).

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use narsor_engine::controller_protocol::{
    BootstrapOutcome, BusyReason, ProtocolService, SleepVerdict,
};
use narsor_protocol::api::OwnerMatch;
use narsor_protocol::internal::{
    BootstrapControllerStatus, BootstrapState, BootstrapStatus, OwnerIdentity, OwnerRuleIdentity,
    OwnerRuleStatus, SleepStatus, SLEEP_STATUS_PATH,
};

use crate::auth_gate::NetworkAuth;
use crate::bootstrap::BootstrapReport;
use crate::catalog_sets::CatalogSets;
use crate::gateway_secret::{require_gateway_secret, GatewaySecret};

/// The bootstrap status route.
pub const BOOTSTRAP_STATUS_PATH: &str = "/internal/v1/bootstrap-status";

/// What the status route reads.
#[derive(Clone)]
pub struct InternalStatusState {
    /// The control plane: the backend's controllers and leases.
    pub control: Arc<ProtocolService>,
    /// The owner store: claimed or not, and the claim code.
    pub auth: Arc<NetworkAuth>,
    /// What the start-up registration did; `None` without
    /// `server.bootstrap_enrollment`.
    pub bootstrap: Option<BootstrapReport>,
}

/// The internal status routes, behind the gateway secret.
pub fn routes(state: InternalStatusState, secret: Arc<GatewaySecret>) -> Router {
    Router::new()
        .route(BOOTSTRAP_STATUS_PATH, get(bootstrap_status))
        .with_state(Arc::new(state))
        .layer(axum::middleware::from_fn_with_state(
            secret,
            require_gateway_secret,
        ))
}

async fn bootstrap_status(
    State(state): State<Arc<InternalStatusState>>,
) -> Result<Json<BootstrapStatus>, StatusCode> {
    let owners = state.auth.owners();
    let controller = match &state.bootstrap {
        Some(report) => Some(controller_status(&state.control, report).map_err(|error| {
            tracing::warn!(%error, "internal status: cannot read the controllers");
            StatusCode::SERVICE_UNAVAILABLE
        })?),
        None => None,
    };
    Ok(Json(BootstrapStatus {
        claimed: owners.is_claimed(),
        claim_code: owners
            .pending_claim_code()
            .map(|code| code.expose().to_string()),
        controller,
        owner_rule: owners.rule_state().map(|rule| OwnerRuleStatus {
            r#match: rule.mode,
            bound: rule.bound,
        }),
    }))
}

fn controller_status(
    control: &ProtocolService,
    report: &BootstrapReport,
) -> Result<BootstrapControllerStatus, String> {
    let status = |state, detail: Option<String>| BootstrapControllerStatus { state, detail };
    let controllers = control
        .controllers()
        .map_err(|error| error.to_string())?
        .controllers;
    if !controllers.is_empty() {
        return Ok(if controllers.iter().any(|view| view.holds_lease) {
            status(BootstrapState::Ready, None)
        } else {
            status(
                BootstrapState::Enrolled,
                Some("a controller is enrolled but holds no lease".to_string()),
            )
        });
    }
    Ok(match &report.registered {
        Some(BootstrapOutcome::Registered { expires_at }) => status(
            BootstrapState::Waiting,
            Some(format!(
                "the code waits for the controller until {}; a server restart re-arms it",
                expires_at.to_rfc3339()
            )),
        ),
        _ => status(
            BootstrapState::NotRegistered,
            Some(
                report
                    .problem
                    .clone()
                    .unwrap_or_else(|| "no bootstrap code is registered".to_string()),
            ),
        ),
    })
}

/// What the sleep status route reads.
struct SleepStatusState {
    control: Arc<ProtocolService>,
    auth: Arc<NetworkAuth>,
    observers_enabled: bool,
    catalog_sets: Option<Arc<CatalogSets>>,
}

/// `GET /internal/v1/sleep-status` for the gateway, behind the gateway
/// secret. `observers_enabled`: whether this server runs its observer
/// worker; without it the automations' schedule cannot keep the instance
/// awake. `catalog_sets`: the server's set updates; while one runs the
/// answer is `busy`, so the gateway does not stop the server during a fetch.
pub fn sleep_status_routes(
    control: Arc<ProtocolService>,
    auth: Arc<NetworkAuth>,
    secret: Arc<GatewaySecret>,
    observers_enabled: bool,
    catalog_sets: Option<Arc<CatalogSets>>,
) -> Router {
    Router::new()
        .route(SLEEP_STATUS_PATH, get(sleep_status))
        .with_state(Arc::new(SleepStatusState {
            control,
            auth,
            observers_enabled,
            catalog_sets,
        }))
        .layer(axum::middleware::from_fn_with_state(
            secret,
            require_gateway_secret,
        ))
}

async fn sleep_status(State(state): State<Arc<SleepStatusState>>) -> Json<SleepStatus> {
    if state
        .catalog_sets
        .as_ref()
        .is_some_and(|sets| sets.is_busy())
    {
        tracing::debug!("sleep status: busy: a catalog set is being updated");
        return Json(SleepStatus::Busy);
    }
    let control = Arc::clone(&state.control);
    let observers_enabled = state.observers_enabled;
    // File reads under advisory locks: keep them off the async workers.
    let verdict = tokio::task::spawn_blocking(move || control.sleep_verdict(observers_enabled))
        .await
        .unwrap_or_else(|error| SleepVerdict::Busy(BusyReason::Unreadable(error.to_string())));
    Json(match verdict {
        SleepVerdict::Busy(reason) => {
            tracing::debug!(%reason, "sleep status: busy");
            SleepStatus::Busy
        }
        SleepVerdict::Idle { until } => idle_status(state.auth.owners(), until),
    })
}

/// The idle answer: an `every_request` rule stands in for the owner (the
/// gateway wakes for whoever matches it); otherwise the bound owner.
fn idle_status(
    owners: &narsor_engine::auth::owner::OwnerStore,
    until: Option<chrono::DateTime<chrono::Utc>>,
) -> SleepStatus {
    if let Some(rule) = owners
        .rule()
        .filter(|rule| rule.mode == OwnerMatch::EveryRequest)
    {
        return SleepStatus::Idle {
            until,
            owner: None,
            claimed: true,
            owner_rule: Some(OwnerRuleIdentity {
                iss: owners.issuer().to_string(),
                claim: rule.claim.clone(),
                value: rule.value.clone(),
            }),
        };
    }
    SleepStatus::Idle {
        until,
        owner: owners.owner().map(|owner| {
            let identity = owner.identity();
            OwnerIdentity {
                iss: identity.issuer,
                sub: identity.subject,
            }
        }),
        claimed: owners.is_claimed(),
        owner_rule: None,
    }
}
