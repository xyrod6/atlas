#!/usr/bin/env bash
# Writes THIRD-PARTY-LICENSES.txt: every package that ends up in the app, with its version and the text of its licence.
# The app carries that file (Settings > About). Run it after a package was added, removed or updated.
#   --check  only says whether the file still names the right packages; nothing is written and nothing is downloaded.
# The texts come from the packages themselves. The speech runtime is one ready-made archive without texts, so those of its
# parts are fetched from their repositories, each pinned by its version and its fingerprint (scripts/licenses.mjs).
set -euo pipefail
# shellcheck source=scripts/lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
cd "$ROOT"

case "${1:-}" in
  "" | --check) ;;
  *) die "unknown option '$1' (use: scripts/licenses.sh [--check])" ;;
esac
[ -d node_modules ] || die "the JavaScript packages are missing. Run ./scripts/setup.sh first."

# Only what is built for the Macs that Atlas runs on.
cargo metadata --format-version 1 --locked --filter-platform aarch64-apple-darwin --manifest-path src-tauri/Cargo.toml |
  node scripts/licenses.mjs "$@"
