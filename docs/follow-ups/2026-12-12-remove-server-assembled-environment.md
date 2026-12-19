# Remove the server-assembled environment (R25)

Since Phase B of the one-server, one-backend change
(docs/plans/2026-12-12-1522-refactor-one-server-one-backend-plan.md, U6–U8),
the controller assembles a task's environment and the server seals only
the task definition. A launch spec sealed before Phase B still carries the
environment the server assembled (no `environment_source` key, read as
`EnvironmentSource::Server`), and its one digest covers that environment.
Such specs keep working through a compatibility path. Every code path that
exists only for them carries this marker:

```rust
// R25: old-spec compatibility — remove when every task created before
// Phase B is archived or refreshed; see
// docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
```

## Removal condition and trigger

Remove the paths below when every task created before Phase B is archived
or refreshed (`task refresh-env` turns its spec into a controller spec).

The trigger is the start-up log line of `narsor-server`:

```text
daemon: unarchived tasks whose environment the server assembled (refresh or archive them; at zero the compatibility path can be removed) count=N
```

When `count` is 0 on every installation, the paths can go.

### Launch spec version 4 no longer runs

Since the removal of workflow schema v1
(docs/plans/2026-12-19-002-refactor-remove-workflow-schema-v1-plan.md, U4),
a launch spec of version 4 is stored only. This build reads it (store,
archive, history, reader workloads), but the controller refuses to start or
resume it and the runner refuses to run it (`unrunnable_launch_spec_version`).
A server-assembled spec of version 4 therefore reaches the run paths below
only through a reader workload; for a runner, they end in that refusal. A
server-assembled spec of version 5 still runs through them. Keep the paths
until the removal condition above is met.

## The paths

| File | Function / item | What it does for old specs |
| --- | --- | --- |
| `crates/narsor-protocol/src/launch.rs` | `EnvironmentSource::Server` | The value an absent `environment_source` key means. |
| `crates/narsor-model/src/domain/task.rs` | `impl Deserialize for TaskLaunchSpec` | Requires `environment` and `resources` in a server-assembled spec. |
| `crates/narsor-model/src/domain/task.rs` | `TaskLaunchSpec::new` | Builds a spec whose environment the server assembled (tests and fixtures). |
| `crates/narsor-model/src/domain/task.rs` | `TaskLaunchSpec::into_controller_spec` | Turns an old spec into a controller spec at a refresh. |
| `crates/narsor-model/src/domain/environment.rs` | `SecretReference::stored_backend` | Keeps the backend id an old reference was stored with, so its digest still verifies. |
| `crates/narsor-engine/src/orchestration/control_plane.rs` | `ControlPlane::request_environment_refresh` | Converts an old spec and keeps its environment pinned until the controller reports a new one. |
| `crates/narsor-server/src/runtime.rs` | `log_server_assembled_tasks` | The start-up count above (the trigger itself). |
| `crates/narsor-controller-runtime/src/controller.rs` | `Controller::assemble_if_missing` | Uses an old spec as it is, without assembling. |
| `crates/narsor-controller-runtime/src/backend.rs` | `WorkloadLaunch::environment_digest` | No `--environment-digest` for an old spec. |
| `crates/narsor-controller/src/local/backend.rs` | `LocalBackend::check_pinned_environment` | With a remote control plane, accepts an old spec's stored environment (only the untrusted-server checks of every launch apply to it, as before Phase B), unless the controller already pinned an environment for the task. |
| `crates/narsor-controller/src/local/container/mod.rs` | `ContainerRunners::run_request` | One digest only for an old spec's container. |
| `crates/narsor-controller/src/kubernetes/manifest.rs` | `plan` (git credentials) | Keeps the stored `secret-name/key` of an old spec's git credential. |
| `crates/narsor-controller/src/kubernetes/manifest.rs` | `plan` (resources) | Uses the resources the server resolved for an old spec. |
| `crates/narsor-runner/src/runner/mod.rs` | `LaunchPin::check` | Accepts an old spec on its one digest. |
| `crates/narsor-runner/src/runner/mod.rs` | `AcceptedReplacement::accept` | Accepts the converted spec of a refreshed old task in place of the storage's old copy. |

When they go, also remove: `EnvironmentSource` itself (every spec is then
a controller spec), the `Option` around `TaskLaunchSpec::environment` in
the digest rule of `TaskLaunchSpec::compute_digest`, the old fixtures in
`tests/fixtures/persisted/` that only these paths read, and the tests that
cover the paths (`backend_contract::a_task_the_server_assembled_runs_with_its_stored_environment`,
`kubernetes_adapter::an_old_spec_starts_with_one_digest_and_its_stored_secret_references`,
`orchestration::a_refresh_asks_the_controller_for_a_new_environment_and_records_what_changed`
in its old-spec part).
