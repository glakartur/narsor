# Residual review findings: fix/transient-image-pull-failure

Source: `ce-code-review` in autofix mode on branch `fix/transient-image-pull-failure`
(HEAD 53db783b, plan `docs/plans/2026-12-20-001-fix-transient-image-pull-failure-plan.md`).
Reviewers: correctness, testing, maintainability, project-standards, reliability,
adversarial. The review applied no autofixes.

## Residual Review Findings

- **P2** `crates/narsor-controller/src/local/container/image.rs:440` — Task image
  retry window can run out during a suspend or daemon outage:
  https://github.com/glakartur/narsor/issues/245
- **P2** `crates/narsor-controller/src/local/container/image.rs:264` — A launch
  that joins an open image retry window can end early:
  https://github.com/glakartur/narsor/issues/246
