# Residual review findings: feat/task-image-update-check

Source: `ce-code-review` in autofix mode (run `20261219-232705-811ba895`) on
branch `feat/task-image-update-check`, base `5ae54cf`, plan
`docs/plans/2026-12-19-003-feat-task-image-update-check-plan.md`. Verdict:
ready with fixes. The review applied 4 safe fixes in commit `6b1a30a`. The
findings below were validated independently and filed as issues.

## Residual Review Findings

- **P1** `crates/narsor-controller/src/local/untrusted.rs:84`: the untrusted-server check ignores `image_components` home sources. A remote control plane can mount host paths through an old-shape spec. [#235](https://github.com/glakartur/narsor/issues/235)
- **P1** `crates/narsor-controller/src/local/container/image.rs:187`: a transient registry pull error fails tasks until the controller restarts. [#236](https://github.com/glakartur/narsor/issues/236)
- **P1** `crates/narsor-controller/src/local/backend.rs:243`: when Docker is not ready at controller start, the capability is not reported, so new tasks are admitted and fail. [#237](https://github.com/glakartur/narsor/issues/237)
- **P1** `crates/narsor-controller/src/local/backend.rs` (`assemble_here`) and `crates/narsor-controller-runtime/src/environment/assemble.rs` (`record_secrets`): with a remote control plane, the published record chooses the image and the released secret names of a local Docker controller. [push security review] [#244](https://github.com/glakartur/narsor/issues/244)
- **P2** `crates/narsor-runner/src/runner/preflight.rs:189`: the runner passwd check ignores NSS users in the host process mode. [#238](https://github.com/glakartur/narsor/issues/238)
- **P2** `crates/narsor-api-client/src/task_image.rs:280`: the one-shot controller subprocess has no timeout. [#239](https://github.com/glakartur/narsor/issues/239)
- **P2** `crates/narsor-controller/src/local/backend.rs:569`: a same-daemon build publishes home sources that a controller with a remote control plane refuses. [#240](https://github.com/glakartur/narsor/issues/240)
- **P2** `crates/narsor-shared/src/task_image_state.rs:338`: the flock and atomic-write helpers are duplicated. Move them into one primitive. [#241](https://github.com/glakartur/narsor/issues/241)
- **P3** `crates/narsor-api-client/src/task_image.rs:704`: `publish_pending` relabels a stale check as current. [#242](https://github.com/glakartur/narsor/issues/242)

## For a person to decide (not filed)

- **P2** `crates/narsor-protocol/src/controller/task/summary.rs:337`: an old client cannot read a task list that holds the new queue reason `task_image_missing`. `docs/operations/updates.md` updates the clients last and gives no warning about this.
- An agent cannot read the output of `narsor-cli image check|build|publish` as data: there is no `--json` output, and the stale task ids are printed only as text.
- Without `helm`, the new Helm render test in `tests/integration/deploy_manifests.rs` is skipped. It has not run locally yet.
