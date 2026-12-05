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
  - "Narsor shows a fresh reading that is still 1 percentage point below Claude Code's /usage"
tags: [claude-code, usage, rate-limit-event, staleness, rounding, precision, tui, web]
---

# Subscription usage % in narsor lags Claude Code: it is a passive copy, not a rounding error

## Context
With one Claude account, Claude Code showed a higher 5h/7d % first. Narsor followed later, then both agreed. Rounding looked like the cause. It is not.

## Guidance
Narsor has no reading of its own. It only parses `rate_limit_event` lines from Claude Code processes that narsor tasks run (`claude_code.rs`, `claude_code/usage.rs`). Claude Code emits such an event only when one of that process's own API responses changes the rounded window value. Use from your own session, claude.ai or other machines shows up only at the next API response of a narsor task. With no task running, the old value stays up to `USAGE_STATE_LIFETIME` (15 min). The clients poll every 15 s (TUI `USAGE_PERIOD`, web `USAGE_PERIOD_MS`), which adds 0-15 s.

Rounding runs the other way: narsor shows `round(100u)`, Claude Code shows `floor(round(1000u)/10)`. For u=0.375 narsor shows 38 and Claude Code 37. Do not switch to `ceil`: it hides no delay and adds a lasting +1.

The source has a precision of 0.01. The API sends the value in the HTTP response headers as text with two decimal places, for example `anthropic-ratelimit-unified-7d-utilization: "0.08"`. Claude Code copies it to `rate_limit_event` without change, and narsor stores it without change. Verified on 2026-12-05 with `ANTHROPIC_LOG=debug claude -p ... --output-format stream-json --verbose`: the header, the stream event and `narsor-cli usage --json` all gave `0.08` for 7d. At the same time, Claude Code showed 9%. Thus a fresh reading can still be 1 percentage point below the value in Claude Code. The 9% probably comes from `/usage`, which reads `/api/oauth/usage` and not the headers. This is not verified, because it needs the OAuth token. It is also not known if the API rounds or truncates to 0.01. If it truncates, a header value of `0.08` can mean anything from 8.0% to 8.99%. Narsor cannot get a more precise value from the stream. Do not try to fix this in narsor's parsing or formatting.

Note: `ANTHROPIC_LOG=debug` output can contain request headers. Delete the output file after the check.

Fix used: show the age of the reading (from `observed_at`) next to each limit. Options not taken: push usage on the event stream (removes only the poll delay), or an active read of `/api/oauth/usage` (needs the OAuth token, crosses the credential boundary).

## Why this matters
Every test checked one step (parse, forward, store, format) and each step was right. The delay belongs to the whole path: a passive source plus polling. The age in the UI is the always-on signal. The split between source delay and poll delay was not measured.

## When to apply
When a usage mismatch with Claude Code is reported, read the age first. A large age means no narsor task made an API call: expected behavior, not a bug. A small age with a difference of 1 percentage point is the 0.01 precision of the API headers: also expected behavior, not a bug.
