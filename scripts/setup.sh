#!/usr/bin/env bash
# Checks that this Mac has what is needed to build Atlas, and says how to get what is missing.
# It installs nothing itself, except the project's JavaScript packages (pnpm install), and asks first.
#
#   scripts/setup.sh [--yes]
#
#   --yes   run pnpm install without asking
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh disable=SC1091
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

yes=0
for arg in "$@"; do
  case "$arg" in
    --yes) yes=1 ;;
    *) die "unknown option '$arg' (use: scripts/setup.sh [--yes])" ;;
  esac
done

missing=0
ok() { printf '  ok       %s\n' "$1"; }
# miss "what is wrong" "what to do"
miss() {
  printf '  MISSING  %s\n           -> %s\n' "$1" "$2"
  missing=$((missing + 1))
}

say "Checking what is needed to build Atlas."

if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
  miss "This terminal runs under Rosetta (Intel mode)." "Open a normal Terminal window and run this again."
elif [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
  ok "Apple silicon"
else
  miss "This Mac has no Apple silicon." "Atlas needs a Mac with an M1 chip or newer."
fi

# The same version that the app itself asks for.
needs="$(sed -n 's/.*"minimumSystemVersion": *"\([0-9.]*\)".*/\1/p' "$ROOT/src-tauri/tauri.conf.json")"
[ -n "$needs" ] || die "tauri.conf.json names no version of macOS."
macos="$(sw_vers -productVersion)"
if [ "${macos%%.*}" -ge "${needs%%.*}" ]; then
  ok "macOS $macos"
else
  miss "macOS $macos is too old ($needs or newer is needed)." "System Settings > General > Software Update"
fi

if xcode-select -p >/dev/null 2>&1; then
  ok "Xcode command line tools"
else
  miss "Xcode command line tools" "xcode-select --install"
fi

# The Rust version is named in rust-toolchain.toml. Asking rustup from / keeps it from downloading anything.
toolchain="$(sed -n 's/^channel *= *"\(.*\)".*/\1/p' "$ROOT/rust-toolchain.toml")"
[ -n "$toolchain" ] || die "rust-toolchain.toml names no Rust version."
get_toolchain="rustup toolchain install $toolchain --component rustfmt,clippy"
if ! command -v rustup >/dev/null 2>&1; then
  miss "Rust (rustup)" "https://rustup.rs (then open a new terminal)"
elif ! (cd / && rustup toolchain list) | grep -q "^$toolchain\([- ]\|$\)"; then
  miss "Rust $toolchain" "$get_toolchain"
else
  components="$(cd / && rustup component list --toolchain "$toolchain" --installed)"
  case "$components" in
    *clippy*rustfmt* | *rustfmt*clippy*) ok "Rust $toolchain with rustfmt and clippy" ;;
    *) miss "Rust $toolchain is there, but rustfmt or clippy is not." "$get_toolchain" ;;
  esac
fi

# The versions of Node that the web build tool (Vite 7) runs on: 20.19 or newer in 20, else 22.12 or newer.
node_ok=0
node_link="https://nodejs.org/en/download (take the LTS version)"
if ! command -v node >/dev/null 2>&1; then
  miss "Node.js" "$node_link"
else
  node="$(node --version)"
  major="${node#v}"
  major="${major%%.*}"
  minor="${node#*.}"
  minor="${minor%%.*}"
  if { [ "$major" -eq 20 ] && [ "$minor" -ge 19 ]; } || { [ "$major" -eq 22 ] && [ "$minor" -ge 12 ]; } || [ "$major" -gt 22 ]; then
    ok "Node.js $node"
    node_ok=1
  else
    miss "Node.js $node is too old (22.12 or newer is needed)." "$node_link"
  fi
fi

pnpm_ok=0
wanted="$(sed -n 's/.*"packageManager": *"\([^"+]*\).*/\1/p' "$ROOT/package.json")"
get_pnpm="npm install -g ${wanted:-pnpm}"
if ! command -v pnpm >/dev/null 2>&1; then
  miss "pnpm" "$get_pnpm"
else
  pnpm="$(cd / && pnpm --version)"
  if [ "${pnpm%%.*}" -ge 10 ]; then
    ok "pnpm $pnpm"
    pnpm_ok=1
  else
    miss "pnpm $pnpm is too old (10 or newer is needed)." "$get_pnpm"
  fi
fi

marker="$ROOT/node_modules/.modules.yaml"
get_packages="cd \"$ROOT\" && pnpm install --frozen-lockfile"
if [ -f "$marker" ] && [ ! "$ROOT/pnpm-lock.yaml" -nt "$marker" ]; then
  ok "JavaScript packages"
elif [ "$node_ok" = 0 ] || [ "$pnpm_ok" = 0 ]; then
  miss "JavaScript packages" "get Node.js and pnpm first, then run this again"
elif [ "$yes" = 1 ] || confirm "Download the project's JavaScript packages now (pnpm install)?"; then
  if (cd "$ROOT" && pnpm install --frozen-lockfile); then
    touch "$marker"
    ok "JavaScript packages"
  else
    miss "JavaScript packages (pnpm install failed, see above)" "$get_packages"
  fi
else
  miss "JavaScript packages" "$get_packages"
fi

say ""
if [ "$missing" -gt 0 ]; then
  say "Missing: $missing. Fix what is marked above, then run ./scripts/setup.sh again."
  exit 1
fi
say "Everything is there. Next: ./scripts/install.sh"
