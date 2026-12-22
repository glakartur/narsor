# Residual review findings: feat/open-git-access

Source: `ce-code-review` autofix run `20261222-002955-a61bc1d6` on branch
`feat/open-git-access` (plan
[2026-12-21-001-feat-open-git-access-plan.md](../plans/2026-12-21-001-feat-open-git-access-plan.md)).
Reviewers: correctness, security, adversarial, testing, maintainability,
project-standards, reliability, api-contract.

Fixed on the branch: SSH user part with brackets (P1, security), host name
case in known hosts (P2, correctness), host key scans that held the
controller step (P1, correctness/reliability/adversarial).

## Residual Review Findings

- P2 `crates/narsor-controller/src/kubernetes/mod.rs:304` — Test the Kubernetes SSH host key wiring — [#250](https://github.com/glakartur/narsor/issues/250)
- P2 `crates/narsor-controller/src/local.rs:447` — Test the repository-address and ssh-host-key helper commands — [#251](https://github.com/glakartur/narsor/issues/251)
- P2 `crates/narsor-controller/src/ssh_host_keys.rs:349` — A HOME SSH config alias makes a Docker or Kubernetes clone wait — [#252](https://github.com/glakartur/narsor/issues/252)
- P2 `crates/narsor-controller/src/ssh_host_keys.rs:292` — Document runner and controller update order for the new SSH flags — [#253](https://github.com/glakartur/narsor/issues/253)
- P3 `crates/narsor-controller/src/ssh_host_keys.rs:121` — Share one bounded-run helper between narsor-exec and the controller — [#254](https://github.com/glakartur/narsor/issues/254)
