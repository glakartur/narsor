#!/bin/sh
# A stand-in for an AI harness CLI (`claude`, `opencode`).
#
# The real harnesses cost money, need credentials and answer differently every
# time, so the test suite never runs them. This script is pointed at by
# `ClaudeCodeAdapter::with_program` / `OpenCodeAdapter::with_program` and is
# driven entirely by files in its own directory, which the test writes:
#
#   stdout, stdout.<n>   what to print on stdout (per call, then the fallback)
#   stderr, stderr.<n>   what to print on stderr (per call, then the fallback)
#   exit, exit.<n>       the exit code (per call, then the fallback; default 0)
#   sleep, sleep.<n>     seconds to sleep after answering (per call, then the
#                        fallback; for timeout tests)
#
# and which it writes back, one set per call:
#
#   count                how many times it has been called
#   cwd.<n>              its working directory
#   action_id.<n>        the value of ORCHESTRATOR_ACTION_ID
#   args.<n>             its arguments, each terminated by a --%ARG%-- line
#   stdin.<n>            what it read on stdin (empty when stdin was closed)
#   mcp_config.<n>       the content of the file named by --mcp-config, as it
#                        was while the harness ran
#   mcp_config_mode.<n>  the permissions of that file and of its directory
set -u

dir=$(dirname "$0")

count=0
if [ -f "$dir/count" ]; then
    count=$(cat "$dir/count")
fi
count=$((count + 1))
# Written to a temporary name and moved into place: a reader that polls
# `count` must never see the file truncated, only the old or the new value.
printf '%s\n' "$count" > "$dir/count.tmp.$$"
mv "$dir/count.tmp.$$" "$dir/count"

pwd > "$dir/cwd.$count"
printf '%s\n' "${ORCHESTRATOR_ACTION_ID-}" > "$dir/action_id.$count"

: > "$dir/args.$count"
for arg in "$@"; do
    printf '%s\n--%%ARG%%--\n' "$arg" >> "$dir/args.$count"
done

previous=
for arg in "$@"; do
    if [ "$previous" = "--mcp-config" ] && [ -f "$arg" ]; then
        cp "$arg" "$dir/mcp_config.$count"
        { stat -c '%a' "$arg"; stat -c '%a' "$(dirname "$arg")"; } > "$dir/mcp_config_mode.$count"
    fi
    previous=$arg
done

# Read in full before answering, as a real harness reading its prompt does.
if [ -t 0 ]; then : > "$dir/stdin.$count"; else cat > "$dir/stdin.$count"; fi

# Output is printed *before* the sleep, and flushed line-by-line (`cat` does
# not buffer), so a streaming reader on the other end of the pipe really does
# see each line arrive before the process is made to hang past a timeout —
# the whole point of the "two lines, then sleep past the timeout" tests.
if [ -f "$dir/stdout.$count" ]; then
    cat "$dir/stdout.$count"
elif [ -f "$dir/stdout" ]; then
    cat "$dir/stdout"
fi

if [ -f "$dir/stderr.$count" ]; then
    cat "$dir/stderr.$count" >&2
elif [ -f "$dir/stderr" ]; then
    cat "$dir/stderr" >&2
fi

if [ -f "$dir/sleep.$count" ]; then
    sleep "$(cat "$dir/sleep.$count")"
elif [ -f "$dir/sleep" ]; then
    sleep "$(cat "$dir/sleep")"
fi

if [ -f "$dir/exit.$count" ]; then
    exit "$(cat "$dir/exit.$count")"
elif [ -f "$dir/exit" ]; then
    exit "$(cat "$dir/exit")"
fi

exit 0
