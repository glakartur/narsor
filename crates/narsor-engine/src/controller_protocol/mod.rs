//! The versioned control-plane protocol for owners, environment controllers
//! and task runners (U2: KTD1, KTD3, KTD4).
//!
//! The control plane ([`crate::orchestration::ControlPlane`]) is the only
//! writer of orchestration state. Nobody else touches its directory:
//! controllers and runners talk to it over this protocol, outbound from
//! their own environment, and clients read normalized views of it.
//!
//! # Controller contract
//!
//! 1. **Enroll** once with an operator-issued one-time code and a key pair
//!    the controller generated (`POST /controller/v1/enroll`); the resulting
//!    identity is scoped to one backend and revocable (R37). Every later
//!    request is signed with the private key — fresh, single-use and bound
//!    to its method, path and body ([`crate::auth::pop`]); the key can be
//!    rotated (`POST /controller/v1/key`).
//! 2. **Lease**: acquire the backend's lease (`POST /controller/v1/lease`)
//!    and renew it well before expiry. Every report carries the lease epoch;
//!    a newer acquisition, a release or a revocation fences older epochs.
//!    Heartbeat (`POST /controller/v1/heartbeat`) so clients can tell a
//!    quiet controller from a gone one.
//! 3. **Fetch** desired commands (`GET /controller/v1/commands`, long-poll
//!    with `wait_secs`). Without `since` the read is full: one command per
//!    task the controller acts on. With `since` — the `cursor` of the last
//!    response it applied — the read is incremental: only the tasks whose
//!    command changed since that response (including changes with no new
//!    generation: runner state, admission, runner progress, reader lease),
//!    and a `Forget` for each that left the desired state. The control plane
//!    keeps what it delivered per controller in memory only; an unknown
//!    cursor (it restarted, the lease epoch changed) is answered in full
//!    (`full: true`). The long-poll ends on such a change or when a reader
//!    lease runs out, never on a heartbeat or a progress-only snapshot.
//!    A command names the task's launch spec by digest only; the controller
//!    fetches the spec to create a workload or start a reader
//!    (`GET /controller/v1/tasks/:id/launch-spec?generation=N`, refused for
//!    a stale generation) and uses it only when its recomputed content
//!    digest equals the command's. It passes that digest to the runner
//!    (`--launch-digest`), never the spec itself.
//! 4. **Acknowledge** (`POST /controller/v1/acks`) the generation it has
//!    taken over. Acknowledgements only ever raise; repeats are harmless.
//!    They record what a controller took over; reads do not depend on them.
//! 5. **Reconcile and report** (`POST /controller/v1/reports`) resource UID,
//!    resource generation, desired generation and lease epoch. Rules a
//!    controller must keep:
//!    * **report `StartAccepted` and see it accepted *before* creating any
//!      resource.** Archive racing a start completes at once on a task no
//!      controller accepted; a resource created before that report would
//!      leak, and a refused report means "do not create";
//!    * name every resource after the task's `resource_key`, so a retried
//!      create finds the existing resource instead of duplicating it (R7);
//!    * never recreate a lost workload: report `WorkloadLost` and wait for
//!      a new desired generation — the owner's or the resume policy's
//!      (R13, D58);
//!    * remove compute for a pause only after the runner acknowledged a
//!      safe point for the current generation
//!      (`runner.safe_point_acknowledged`); the control plane refuses
//!      `PausedAtSafePoint` otherwise (KTD2);
//!    * issue each new runner incarnation its own credential
//!      (`POST /controller/v1/tasks/:id/runner-credentials`) and mount it
//!      read-only; never use exec or port-forward into the workload.
//!    * issue each automation worker incarnation its own credential
//!      (`POST /controller/v1/observer-worker-credentials`), and revoke it
//!      when that worker is torn down.
//!
//! # Runner contract
//!
//! A runner holds a short-lived credential bound to its task, its launch
//! generation and its incarnation. A newer incarnation's credential, a
//! newer start/resume or archival makes it stop working. On its first start
//! a working runner fetches its task's launch spec (`GET
//! /runner/v1/launch-spec`, refused to a reader) and accepts it only when
//! its recomputed content digest equals the one its controller passed; later
//! starts and the reader use the copy on task storage. The runner posts
//! snapshots (`POST /runner/v1/snapshots`: cursors and summaries only),
//! long-polls (`GET /runner/v1/poll`) for its directive and for owner
//! answers to exactly the input request it waits on, acknowledges each
//! answer, and renews its credential. The same poll announces task
//! materials the owner uploaded (U9, [`crate::materials`]): the runner
//! fetches and verifies them over `/runner/v1/materials/…`, acknowledges
//! each, and publishes the documents its task leaves for the owner. Losing the control plane never stops
//! it (R14): it keeps working and reports a later cursor when it can.
//!
//! # Owner contract
//!
//! Clients see [`wire::TaskSummary`]s, issue idempotent owner commands,
//! submit input for the runner's current request, and follow a durable
//! event stream that replays from a cursor before going live. Raw workspace
//! files, secret values and raw transcripts are never part of any of it.
//!
//! * [`wire`] — every request and response (from `crate::controller_client`);
//! * [`credentials`] — identities, enrollment codes, runner secrets,
//!   controller keys and the pluggable checks;
//! * [`service`] — the server-side handling, independent of HTTP;
//! * [`client`] — typed controller and runner clients (from
//!   `crate::controller_client`).
//!
//! The HTTP routers, credential gates and handlers live in `narsor-server`.

pub use crate::controller_client::client;
pub mod credentials;
pub mod error;
pub mod service;
mod views;
pub use crate::controller_client::wire;

pub use client::{ClientOptions, ControllerClient, RunnerClient};
pub use credentials::{
    ControllerAuthenticator, ControllerIdentity, CredentialStore, EgressReporterIdentity,
    ObserverWorkerKey, RunnerAuthenticator, RunnerIdentity, RunnerRole,
};
pub use error::{ProtocolError, ProtocolResult};
pub use service::{
    image_problems, task_actions, task_panel, AutoResumePass, AutomationWorkerPolicy,
    BootstrapOutcome, BusyReason, ClaimedObserverRun, EffectiveEgressAllowlist, ObserverPass,
    ProtocolConfig, ProtocolService, RunOutcome, RunReport, SleepVerdict, SlotReleasePass,
    SlotReleaseTimings, WorkerPlacement, WorkerScope, LOCAL_OWNER,
};
pub use wire::*;
