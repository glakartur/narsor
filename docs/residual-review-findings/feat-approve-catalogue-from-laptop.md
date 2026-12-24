# Residual review findings: feat/approve-catalogue-from-laptop

Source: ce-code-review run 20261224-052739-bfa2f6a4 (mode:autofix) on branch
`feat/approve-catalogue-from-laptop`, plan
`docs/plans/2026-12-23-2336-feat-approve-catalogue-from-laptop-plan.md`.
The findings come from reading the code. None was reproduced at run time.

## Residual Review Findings

- P1 `crates/narsor-catalog-client/src/images/local.rs:390`: An agreed version
  script can run sibling files of its set that no consent covers.
  [#263](https://github.com/glakartur/narsor/issues/263)
- P2 `crates/narsor-catalog-client/src/client.rs:816`: Restore activates a
  version whose images the controller cannot run.
  [#264](https://github.com/glakartur/narsor/issues/264)
- P2 `crates/narsor-catalog-client/src/client.rs:869`: Lost restore answer:
  the next merge overwrites the owner's own folder.
  [#265](https://github.com/glakartur/narsor/issues/265)
- P2 `crates/narsor-catalog-client/src/merge.rs:57`: Interrupted merge or
  download leaves half an item and reports a false conflict.
  [#266](https://github.com/glakartur/narsor/issues/266)
- P2 `crates/narsor-catalog-client/src/signals.rs:73`: A second Ctrl-C does
  nothing while a version is sent.
  [#267](https://github.com/glakartur/narsor/issues/267)
- P2 `crates/narsor-catalog-client/src/state.rs:269`: Image cleanup never runs
  where no client used the instance.
  [#268](https://github.com/glakartur/narsor/issues/268)
- P2 `crates/narsor-catalog/src/sets/sync.rs:442`: A file name in a set that
  is not UTF-8 blocks status, diff, check and approve in the CLI.
  [#269](https://github.com/glakartur/narsor/issues/269)
- P2 `crates/narsor-observer-worker/src/worker.rs:504`: Worker runs start
  scripts while their secrets are missing.
  [#270](https://github.com/glakartur/narsor/issues/270)
- P2 `crates/narsor-web/ui/js/ui/catalogue.js:326`: The web consent does not
  wrap long lines, so spaces can move a command out of view.
  [#271](https://github.com/glakartur/narsor/issues/271)
- P2 `src/tui/task_app/catalogue.rs:876`: Failed read after a selection change
  restarts in an endless loop.
  [#272](https://github.com/glakartur/narsor/issues/272)
- P2 `src/tui/task_app/layout.rs:197`: A question of the catalogue still takes
  y while the terminal is too small to show it.
  [#273](https://github.com/glakartur/narsor/issues/273)
- P3 `crates/narsor-api-client/src/api/client.rs:1133`: The client reads a
  catalogue version from the server without a size limit.
  [#274](https://github.com/glakartur/narsor/issues/274)
- P3 `crates/narsor-web/ui/js/catalogue.js:113`: Buttons unlock before the
  state is read again after an action.
  [#275](https://github.com/glakartur/narsor/issues/275)

## Not filed

- P3 `crates/narsor-catalog-client/src/client.rs:543`: an automatic check holds
  the lock of an approval while it fetches sets, up to 10 minutes for each set.
- `narsor-cli catalog` without a terminal cannot preview a restore, skip new
  versions, discard a version that was not sent or create the example
  catalogue. In a terminal it cannot skip versions while an approval is
  blocked. No `catalog` command has a JSON output.
