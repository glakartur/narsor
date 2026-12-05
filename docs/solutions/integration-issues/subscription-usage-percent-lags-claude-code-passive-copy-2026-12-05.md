---
title: "Subscription usage % in narsor lags Claude Code: it is a passive copy, not a rounding error"
date: 2026-12-05
category: integration-issues
module: narsor-exec
problem_type: integration_issue
component: tooling
severity: low
applies_when:
  - "Someone reports that the 5h/7d usage % in narsor differs from, or trails, the value in Claude Code"
  - "A change proposes to fix the usage display by changing rounding or the poll period"
tags: [claude-code, usage, rate-limit-event, staleness, rounding, tui, web]
---

# Subscription usage % in narsor lags Claude Code: it is a passive copy, not a rounding error

## Context
With one Claude account, Claude Code showed a higher 5h/7d % first. Narsor followed later, then both agreed. Rounding looked like the cause. It is not.

## Guidance
Narsor has no reading of its own. It only parses `rate_limit_event` lines from Claude Code processes that narsor tasks run (`claude_code.rs`, `claude_code/usage.rs`). Claude Code emits such an event only when one of that process's own API responses changes the rounded window value. Use from your own session, claude.ai or other machines shows up only at the next API response of a narsor task. With no task running, the old value stays up to `USAGE_STATE_LIFETIME` (15 min). The clients poll every 15 s (TUI `USAGE_PERIOD`, web `USAGE_PERIOD_MS`), which adds 0-15 s.

Rounding runs the other way: narsor shows `round(100u)`, Claude Code shows `floor(round(1000u)/10)`. For u=0.375 narsor shows 38 and Claude Code 37. Do not switch to `ceil`: it hides no delay and adds a lasting +1.

Fix used: show the age of the reading (from `observed_at`) next to each limit. Options not taken: push usage on the event stream (removes only the poll delay), or an active read of `/api/oauth/usage` (needs the OAuth token, crosses the credential boundary).

## Why this matters
Every test checked one step (parse, forward, store, format) and each step was right. The delay belongs to the whole path: a passive source plus polling. The age in the UI is the always-on signal. The split between source delay and poll delay was not measured.

## When to apply
When a usage mismatch with Claude Code is reported, read the age first. A large age means no narsor task made an API call: expected behavior, not a bug.
