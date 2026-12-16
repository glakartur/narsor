# Residual review findings: feat/gateway-confidential-oidc-login

Source: `ce-code-review mode:autofix`, run `20261216-190333-f67d416f`, with the plan
[feat: Sign in through the gateway with a confidential OIDC client](../plans/2026-12-16-001-feat-gateway-confidential-oidc-login-plan.md).

## Residual Review Findings

- **P3** `crates/narsor-gateway/src/login/routes.rs` (`Login::callback`): a page
  reload during the code exchange leaves the CLI waiting. Filed: https://github.com/glakartur/narsor/issues/222
