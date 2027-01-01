#!/usr/bin/env bash
# Tests what setup.sh says about the version of macOS. It changes nothing: without a terminal, setup.sh installs nothing.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# says VERSION: what setup.sh says about macOS on a Mac with this version.
says() {
  printf '#!/bin/sh\necho %s\n' "$1" >"$tmp/sw_vers"
  chmod +x "$tmp/sw_vers"
  PATH="$tmp:$PATH" "$here/setup.sh" </dev/null 2>&1 | grep -E '(ok|MISSING) +macOS' || true
}

failures=0
expect() {
  local said
  said="$(says "$1")"
  case "$said" in
    *"$2"*) ;;
    *)
      echo "FAIL: macOS $1: '$said', expected '$2'" >&2
      failures=$((failures + 1))
      ;;
  esac
}

# The app starts on 15.0 and newer (minimumSystemVersion in tauri.conf.json).
expect 14.7.1 "MISSING  macOS 14.7.1 is too old (15.0 or newer is needed)."
expect 15.0 "ok       macOS 15.0"
expect 26.2 "ok       macOS 26.2"

[ "$failures" = 0 ] || exit 1
echo "setup test: all passed"
