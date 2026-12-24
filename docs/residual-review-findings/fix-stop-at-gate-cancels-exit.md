# Residual review findings: fix/stop-at-gate-cancels-exit

Source: ce-code-review run 20261224-073933-9ad3b494 (mode:autofix) on branch
`fix/stop-at-gate-cancels-exit`, plan
`docs/plans/2026-12-24-0700-fix-stop-at-gate-cancels-exit-plan.md`.
The findings come from reading the code. None was reproduced at run time.

## Residual Review Findings

- P2 `crates/narsor-engine/src/controller_protocol/service/sleep.rs:81`: A
  paused task with a kept exit command keeps the instance awake.
  [#277](https://github.com/glakartur/narsor/issues/277)
- P2 `crates/narsor-engine/src/orchestration/gate_exit.rs:158`: An exit
  command repeated at launch skips the recovery of an interrupted step.
  [#278](https://github.com/glakartur/narsor/issues/278)
- P3 `crates/narsor-engine/src/controller_protocol/service/operator/input.rs:137`:
  An exit chosen at a stopped task may not resume it after a concurrent
  generation change.
  [#279](https://github.com/glakartur/narsor/issues/279)
- P3 `crates/narsor-engine/src/orchestration/runner_state.rs:975`: The answer
  is offered while a stopping task refuses it.
  [#280](https://github.com/glakartur/narsor/issues/280)

## Below the confidence limit

One reviewer reported these with confidence 50. No ticket exists for them.

- P2 `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs:59`:
  A client that repeats an identical stop request after the task stopped
  before the cut and was resumed can mark the running task as stopped.
- P3 `crates/narsor-observer-worker/src/worker.rs:1263`: A killed script can
  leave the tasks that read its output running for a time.
