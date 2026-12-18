# Residual review findings: feat/client-server-setting

Source: ce-code-review autofix run 20261218-005559-a05cf157 on branch
`feat/client-server-setting` (plan:
`docs/plans/2026-12-18-001-feat-client-server-setting-plan.md`).

## Residual Review Findings

- P3 `src/cli/client_server.rs:74`: `auth login` says "The saved server is X" when X comes from `NARSOR_CLIENT__SERVER`. Filed: https://github.com/glakartur/narsor/issues/229
