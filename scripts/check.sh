#!/usr/bin/env bash
# All checks, the same ones that run on GitHub: format, lint, tests, types and the search for private data.
#
#   scripts/check.sh
#
# Independent parts run at the same time. The exit code is not 0 if any part failed.
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh disable=SC1091
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

[ $# -eq 0 ] || die "check.sh takes no options."
if ! command -v pnpm >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1 || [ ! -d "$ROOT/node_modules" ]; then
  die "something is missing. Run ./scripts/setup.sh first."
fi
cd "$ROOT"

# Rust needs a dist/ folder to compile. A real build of the web part replaces this placeholder.
if [ ! -f dist/index.html ]; then
  mkdir -p dist
  echo '<!doctype html><title>Atlas: not built</title>' >dist/index.html
fi

logs="$(mktemp -d)"

# Stops a process and everything it started, so that Ctrl-C leaves nothing running.
stop_tree() {
  local child
  for child in $(pgrep -P "$1" || true); do
    stop_tree "$child"
  done
  kill "$1" 2>/dev/null || true
}
interrupted() {
  local job
  for job in $(jobs -p); do
    stop_tree "$job"
  done
  exit 130
}
trap 'rm -rf "$logs"' EXIT
trap interrupted INT TERM

# step NAME COMMAND...: runs one check and keeps its output for the end.
step() {
  local name="$1" start=$SECONDS
  shift
  if "$@" >"$logs/$name.log" 2>&1; then
    printf '  ok      %s (%ss)\n' "$name" $((SECONDS - start))
  else
    printf '  FAILED  %s (%ss)\n' "$name" $((SECONDS - start))
    touch "$logs/$name.failed"
  fi
}

# The Rust checks share one build folder, so they run one after another.
rust() {
  local manifest=src-tauri/Cargo.toml
  step rust-format cargo fmt --manifest-path "$manifest" --all -- --check
  step rust-lint cargo clippy --manifest-path "$manifest" --workspace --all-targets --locked -- -D warnings
  step rust-tests cargo test --manifest-path "$manifest" --workspace --locked --no-fail-fast
}

say "Running all checks."
rust &
step types pnpm run typecheck &
step web-tests pnpm run test &
step privacy scripts/privacy-scan.sh &
step privacy-scan-test scripts/privacy-scan.test.sh &
step setup-test scripts/setup.test.sh &
step licenses scripts/licenses.sh --check &
wait

failed=""
for mark in "$logs"/*.failed; do
  [ -e "$mark" ] || continue
  name="$(basename "$mark" .failed)"
  failed="$failed $name"
  say ""
  say "----- output of $name -----"
  cat "$logs/$name.log"
done

say ""
if [ -n "$failed" ]; then
  say "Failed:$failed"
  exit 1
fi
say "All checks passed."
