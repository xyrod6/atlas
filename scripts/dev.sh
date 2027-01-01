#!/usr/bin/env bash
# Runs Atlas from source, and reloads it when the code changes.
#
#   scripts/dev.sh [--dev-tools] [--dry-run]
#
#   --dev-tools   also build the developer tools (a box to type a request, for testing). Never for daily use.
#   --dry-run     only say what would be run
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh disable=SC1091
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

dry=0
command=(pnpm tauri dev)
for arg in "$@"; do
  case "$arg" in
    --dev-tools) command+=(--features dev-tools) ;;
    --dry-run) dry=1 ;;
    *) die "unknown option '$arg' (use: scripts/dev.sh [--dev-tools] [--dry-run])" ;;
  esac
done

if [ "$dry" = 1 ]; then
  say "Would run in $ROOT: ${command[*]}"
  exit 0
fi

if ! command -v pnpm >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1 || [ ! -d "$ROOT/node_modules" ]; then
  die "something is missing. Run ./scripts/setup.sh first."
fi
cd "$ROOT"
exec "${command[@]}"
