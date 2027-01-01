# shellcheck shell=bash
# Helpers shared by the scripts in this folder. It is read by them and does nothing on its own.

# shellcheck disable=SC2034 # used by the scripts that read this file
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"

# Rust's own folder, for a terminal that was opened before Rust was installed.
if [ -d "$HOME/.cargo/bin" ]; then
  PATH="$PATH:$HOME/.cargo/bin"
fi

say() { printf '%s\n' "$*"; }

die() {
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

# A program names the source files it was built from, for its error messages. With this they are named as if they had
# been in /atlas and /cargo, and not in your home folder. Of the prefixes that fit, Rust takes the last one.
leave_out_paths() {
  local cargo="${CARGO_HOME:-$HOME/.cargo}" between=$'\x1f' flags
  flags="--remap-path-prefix=$HOME=/build"
  flags="$flags$between--remap-path-prefix=$cargo/registry/src=/cargo"
  flags="$flags$between--remap-path-prefix=$cargo/git/checkouts=/cargo"
  flags="$flags$between--remap-path-prefix=$ROOT=/atlas"
  export CARGO_ENCODED_RUSTFLAGS="$flags"
}

# confirm "Question?": succeeds on yes. Without a terminal to ask on, the answer is no.
confirm() {
  local answer
  if [ ! -t 0 ]; then
    say "$1 [y/N] no (there is no terminal to ask on)"
    return 1
  fi
  printf '%s [y/N] ' "$1"
  read -r answer || return 1
  case "$answer" in
    [yY] | [yY][eE][sS]) return 0 ;;
    *) return 1 ;;
  esac
}
