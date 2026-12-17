# Residual Review Findings — feat/one-step-user-onboarding

Source: `ce-code-review` in autofix mode (run `20261217-224611-90161b09`),
reviewing `feat/one-step-user-onboarding` against `main` (`1a57990`). The
review applied two fixes (commit `1e520da`). The findings below were not
auto-fixed and are filed as issues.

## Residual Review Findings

- **P2** `crates/narsor-server/src/auth_gate.rs:539` — Owner rule: an
  unverified e-mail is reported as "assigned to another identity" —
  [#226](https://github.com/glakartur/narsor/issues/226)
- **P3** `crates/narsor-server/src/auth_gate.rs:116` — Owner rule: an
  owner-record write failure is reported as "not owner" —
  [#227](https://github.com/glakartur/narsor/issues/227)
