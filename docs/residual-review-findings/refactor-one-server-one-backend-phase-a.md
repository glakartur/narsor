# Residual review findings: refactor/one-server-one-backend-phase-a

Source: ce-code-review run `20261212-174000-6e78901f` (mode:autofix) over `18c4aba..414d641`, Phase A (U1–U5, U13) of `docs/plans/2026-12-12-1522-refactor-one-server-one-backend-plan.md`. Verdict: Ready with fixes. The safe fixes are in commit 6afd13b.

## Residual Review Findings

- **P1** `crates/narsor-server/src/local_controller.rs:225` — Local controller readiness accepts another controller's lease — https://github.com/glakartur/narsor/issues/200
- **P2** `crates/narsor-engine/src/environment/catalog.rs:164` — Stale backend file on the chart volume crash-loops an external server — https://github.com/glakartur/narsor/issues/201
- **P2** `crates/narsor-engine/src/environment/catalog.rs:169` — VM upgrade to controller: local ignores the declared backend file — https://github.com/glakartur/narsor/issues/202
- **P2** `crates/narsor-controller/src/local.rs:455` — controller.local.workspace_roots is resolved but not enforced — https://github.com/glakartur/narsor/issues/203
- **P2** `tests/integration/server_config.rs:370` — No end-to-end test for AE1/AE3 (network local controller, external queueing) — https://github.com/glakartur/narsor/issues/204
- **P2** `deploy/helm/narsor-instance/templates/_helpers.tpl:98` — No test of the rendered chart (controller: external, no default backend) — https://github.com/glakartur/narsor/issues/205
- **P3** `crates/narsor-server/src/bootstrap.rs:27` — Bootstrap enrollment is accepted with server.controller: local — https://github.com/glakartur/narsor/issues/206
- **P3** `crates/narsor-engine/src/orchestration/model.rs:269` — Rename BackendLease: the lease is now server-wide — https://github.com/glakartur/narsor/issues/207
- **P3** `crates/narsor-server/src/controller_protocol/test_support.rs:21` — NoLaunches test resolver stub is copied three times — https://github.com/glakartur/narsor/issues/208

## Report-only findings (need a human decision)

- **P1** `crates/narsor-engine/src/controller_protocol/service/runner_channel/controller_commands.rs:114` — The lease holder takes over the tasks of every former backend, including tasks sealed for another platform (for example a workstation task given to a Kubernetes controller). Decide whether `updates.md` requires archiving or stopping such tasks before the update, or whether the server keeps a retained backend id and leaves them out.
- **P2** `docs/operations/updates.md` — No update note for Phase A (removed wire fields, required `server.controller` on a network server, controller identities to review, all binaries together). The plan puts this in U12 (Phase C), but Phase A is released alone.
- **P2** `crates/narsor-protocol/src/controller/enrollment.rs:11` — During a rolling update, an older external controller cannot parse enroll, heartbeat and lease answers that no longer carry `backend_id`.
