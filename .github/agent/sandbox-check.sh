#!/usr/bin/env bash
# Compile checks for the issue agent's sandbox.
#
# One bash call of the agent lasts at most a few minutes, a cold Rust build
# takes longer. `start` therefore runs cargo detached and returns at once;
# `wait` blocks for a short while and reports a bounded summary.
#
#   sandbox-check.sh start clippy                  the whole workspace, as in CI
#   sandbox-check.sh start test -p <crate> [args]  the tests of one crate
#   sandbox-check.sh wait
#
# `wait` exits 0 passed, 1 failed, 2 unavailable, 3 still running, 4 lost.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
state=${CHECK_STATE_DIR:-${TMPDIR:-/tmp}/neodysk-check}
wait_seconds=${CHECK_WAIT_SECONDS:-100}     # below the 120 s default of a bash call
start_seconds=${CHECK_START_SECONDS:-10}
limit_seconds=${CHECK_LIMIT_SECONDS:-2700}  # a hung test must not run forever
log=$state/log

# shellcheck source=/dev/null
[ ! -f "$HOME/.cargo/env" ] || . "$HOME/.cargo/env"

unavailable() {
  echo "UNAVAILABLE: $1. Push without a local check; CI runs it."
  exit 2
}

running() { [ -f "$state/pid" ] && kill -0 "$(cat "$state/pid")" 2>/dev/null; }

start() {
  local kind=${1:-}
  [ $# -eq 0 ] || shift
  local command
  case "$kind" in
    clippy) command=(cargo clippy --workspace --all-targets --locked -- -D warnings) ;;
    test)
      [ "${1:-}" = -p ] || { echo "usage: $0 start test -p <crate> [args]" >&2; exit 64; }
      command=(cargo test --locked "$@")
      ;;
    *) echo "usage: $0 start clippy | start test -p <crate> [args]" >&2; exit 64 ;;
  esac
  command -v cargo >/dev/null || unavailable "cargo is not installed"
  command -v cc >/dev/null || unavailable "the sandbox has no C compiler"

  # A newer check replaces the running one: its result would be stale.
  if running; then kill -- "-$(cat "$state/pid")" 2>/dev/null || true; fi
  mkdir -p "$state"
  rm -f "$state/exit" "$state/pid"
  printf '%s\n' "${command[*]}" >"$state/command"
  date +%s >"$state/started"
  # The job writes its own exit status, so it is known after this shell is gone.
  # shellcheck disable=SC2016
  (cd "$root/rust" && CARGO_TERM_COLOR=never exec setsid nohup bash -c '
    state=$1 limit=$2; shift 2
    echo $$ >"$state/pid"
    # In the foreground, cargo stays in this process group: one kill ends all.
    code=0; timeout --foreground "$limit" "$@" || code=$?
    trap "" TERM; kill -- -$$
    echo "$code" >"$state/exit.new" && mv "$state/exit.new" "$state/exit"
  ' check "$state" "$limit_seconds" "${command[@]}" >"$log" 2>&1 </dev/null) &
  local deadline=$((SECONDS + start_seconds))
  while [ ! -s "$state/pid" ]; do
    [ "$SECONDS" -lt "$deadline" ] || unavailable "the check did not start: $(tail -n 1 "$log")"
    sleep 0.1
  done
  echo "STARTED: ${command[*]}"
}

report() {
  [ -f "$state/command" ] || { echo "No check was started."; exit 64; }
  local deadline=$((SECONDS + wait_seconds))
  while [ ! -f "$state/exit" ] && running && [ "$SECONDS" -lt "$deadline" ]; do sleep 1; done
  local elapsed=$(($(date +%s) - $(cat "$state/started")))
  # `running` can turn false right after the exit status was written.
  if [ -f "$state/exit" ]; then
    local code
    code=$(cat "$state/exit")
    if [ "$code" = 0 ]; then
      echo "PASSED after ${elapsed}s: $(cat "$state/command")"
      exit 0
    fi
    echo "FAILED (exit $code) after ${elapsed}s: $(cat "$state/command")"
    # Compiler errors and failed tests first; else the end of the log says why.
    grep -nE -A 14 "^(error|warning: unused)|panicked at|^test .* FAILED" "$log" | head -120 || true
    echo "--- end of $log"
    tail -8 "$log"
    exit 1
  fi
  if running; then
    echo "RUNNING for ${elapsed}s; last line: $(tail -n 1 "$log" | cut -c1-160)"
    echo "Run 'wait' again."
    exit 3
  fi
  echo "LOST: the check died without a result (out of memory?). Start it once more."
  exit 4
}

case "${1:-}" in
  start) shift; start "$@" ;;
  wait) report ;;
  *) echo "usage: $0 start clippy | start test -p <crate> [args] | wait" >&2; exit 64 ;;
esac
