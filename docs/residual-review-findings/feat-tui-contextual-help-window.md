# Residual Review Findings — feat/tui-contextual-help-window

Source: `ce-code-review mode:autofix` run `20261204-205315-0e90aefd` on branch
`feat/tui-contextual-help-window` against `origin/main` (`e17dde7`), plan
`docs/plans/2026-12-04-002-feat-tui-contextual-help-window-plan.md`.
Three `safe_auto` fixes were applied in the review commit.

## Residual Review Findings

- **P2** `src/tui/keymap.rs` (`help_content_in`) — Two parallel help models duplicate the scope walk and grouping — filed as https://github.com/glakartur/narsor/issues/174
- **P3** `src/tui/help_window.rs` (`row_lines`) — Key column leaves no room for descriptions on narrow terminals — filed as https://github.com/glakartur/narsor/issues/175

## Pre-existing (not filed)

- **P3** `src/tui/task_app/mod.rs` (`on_key`) — `D` and `F5` act behind the open help, which stays open; the checks ran before the help branch already before this change.
