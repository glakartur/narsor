---
title: "TUI content never touches a frame"
date: 2026-12-26
category: conventions
module: tui
problem_type: convention
component: tooling
severity: low
applies_when:
  - "A new TUI view or window draws content inside a frame"
  - "A framed TUI view or window changes its layout"
tags:
  - tui
  - layout
  - padding
  - diff
---

# TUI content never touches a frame

## Rule

Text, lists and questions in a framed TUI view stand one blank column and one
blank row away from the frame. Do not count margins in the view. Give the frame
the shared padding and take the content area from `Block::inner`:

```rust
let block = styles.padded(styles.popup(&title, role));
let inner = block.inner(area);
```

`Styles::padded` in `src/tui/style.rs` is the one helper. Its doc comment
states this rule.

## Who follows it

- **Catalogue** follows it now.
- Tasks, History, Automations and Repositories do not. They follow the rule
  when they change next.

## Related

- A question in a view has a blank row above and below it. It never touches
  the text above it or the bottom frame.
- Diff rows get their background inside the padded area only, so the padding
  columns stay blank. See `src/tui/diff.rs` and
  `docs/solutions/design-patterns/tui-row-background-from-semantic-flag-after-render-2026-10-30.md`.
