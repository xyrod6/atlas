#!/usr/bin/env bash
# Tests privacy-scan.sh on made-up files in a temporary repository.
# Every sample is put together from pieces, so that this file itself is clean.
set -euo pipefail

scan="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/privacy-scan.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
repo="$tmp/repo"
git init -q "$repo"
mkdir -p "$repo/scripts"

failures=0
fail() {
  echo "FAIL: $1" >&2
  failures=$((failures + 1))
}
# scan_repo: sets $output and $status.
scan_repo() {
  status=0
  output="$("$scan" "$repo" 2>&1)" || status=$?
}

digits=0123456789
hex="a1b2c3d4e5f6a7b8c9d0${digits}ef"
# kind|sample: each must be found, on its own line of found.txt.
samples=(
  "home folder|open /Users""/someone/notes.txt"
  "home folder|open /home""/someone/notes.txt"
  "home folder|C:\\Users""\\someone\\notes.txt"
  "mail address|write to jane.roe""@""corp-mail.io today"
  "private network address|host 10.""1.2.3 answers"
  "private network address|http://192.""168.0.12:8080/"
  "private network address|172.""20.0.5"
  "private network address|100.""101.5.6"
  "private host name|ssh nas.""local"
  "private host name|https://git.corp.""internal/repo"
  "private key or certificate|-----BEGIN ""OPENSSH PRIVATE KEY-----"
  "key or token|use sk-""ant-api03-${hex}"
  "key or token|ghp""_${hex}${hex}"
  "key or token|AKIA""ABCDEFGHIJKLMNOP"
  "key or token|hf""_${hex}"
  "value next to a key-like name|API_KEY=""${hex}"
  "value next to a key-like name|\"client_secret\": \"""Zm9vYmFy${digits}QmF6\""
  "value next to a key-like name|Authorization: Bearer ""${hex}"
  "private word|the ZebraCorp ""project"
)
for sample in "${samples[@]}"; do
  printf '%s\n' "${sample#*|}" >>"$repo/found.txt"
done
printf 'zebracorp\n\n' >"$repo/.private-words"
printf '.private-words\nignored.txt\n' >"$repo/.gitignore"

scan_repo
[ "$status" = 1 ] || fail "planted samples: exit code $status, expected 1"
line=0
for sample in "${samples[@]}"; do
  line=$((line + 1))
  grep -qF "found.txt:$line: ${sample%%|*}:" <<<"$output" || fail "line $line not found as ${sample%%|*}"
done
for secret in "$hex" "someone/notes" "jane.roe" "192.""168.0.12"; do
  grep -qF "$secret" <<<"$output" && fail "a find was printed in full: $secret"
done

# What must pass.
cat >"$repo/found.txt" <<TEXT
/Users/dev/project and /Users/Shared/file and /Users/\$USER and /Users/<name>
noreply@anthropic.com jane@example.com 1234+jane@users.noreply.github.com git@github.com:owner/repo.git
icons/128x128@2x.png react@19.0.0-rc.abc @types/node@22.1.0
127.0.0.1 0.0.0.0 8.8.8.8 172.32.0.1 100.128.0.1 version 10.1.2.3.4
.claude/settings.local.json ~/.local/bin *.local http://localhost:1420 http://ipc.localhost
checksum = "${hex}"
let token = uuid::Uuid::new_v4().to_string(); let api_key = read_key_from_the_keychain()?;
TEXT
# An ignored file is not published, so it is not scanned.
printf 'zebracorp\n' >"$repo/ignored.txt"
scan_repo
[ "$status" = 0 ] || fail "allowed samples were reported: $output"

# New files, file names, binary files and symlinks are all looked at.
printf 'x\n' >"$repo/zebracorp-notes.txt"
printf '\0\0 /Users%s/x.png\n' "/someone" >"$repo/picture.bin"
ln -s "/Users""/someone/file" "$repo/link"
scan_repo
grep -qF "zebracorp-notes.txt (its name): private word" <<<"$output" || fail "file name not checked"
grep -qF "picture.bin:1: home folder" <<<"$output" || fail "binary file not checked"
grep -qF "link:1: home folder" <<<"$output" || fail "symlink not checked"

# The allow list silences a file, and only with a reason.
rm "$repo/zebracorp-notes.txt"
printf 'picture.bin # test\nlink # test\n' >"$repo/scripts/privacy-allow.txt"
scan_repo
[ "$status" = 0 ] || fail "allow list: $output"
printf 'link\n' >"$repo/scripts/privacy-allow.txt"
scan_repo
[ "$status" = 2 ] || fail "an allow list entry without a reason was accepted"

# A folder that is not a repository must not count as clean.
mkdir "$tmp/plain"
status=0
GIT_CEILING_DIRECTORIES="$tmp" "$scan" "$tmp/plain" >/dev/null 2>&1 || status=$?
[ "$status" = 2 ] || fail "no repository: exit code $status, expected 2"

# A built app: the paths of the Mac that built it, in whatever file. Not those of the public one that built a library.
app="$tmp/Atlas.app"
mkdir -p "$app/Contents/MacOS"
printf '\0\0/atlas/src/main.rs\0/cargo/index/a.rs\0/Users%s/work/b.cc\0' "/runner" >"$app/Contents/MacOS/Atlas"
status=0
output="$("$scan" --app "$app" 2>&1)" || status=$?
[ "$status" = 0 ] || fail "a clean app: $output"
for place in "/Users""/someone/atlas" "$HOME/atlas"; do
  # On the public build Mac the home folder is the one name that is allowed, so there is nothing to find.
  case "$place" in "/Users""/runner"/*) continue ;; esac
  printf '\0\0%s/src/main.rs\0' "$place" >"$app/Contents/MacOS/Atlas"
  status=0
  output="$("$scan" --app "$app" 2>&1)" || status=$?
  [ "$status" = 1 ] && grep -qF "MacOS/Atlas:1: home folder" <<<"$output" || fail "a path in an app was not found: $output"
done
for wrong in "$tmp/none.app" ""; do
  status=0
  "$scan" --app "$wrong" >/dev/null 2>&1 || status=$?
  [ "$status" = 2 ] || fail "no app: exit code $status, expected 2"
done

if [ "$failures" -gt 0 ]; then
  echo "privacy-scan test: $failures failed" >&2
  exit 1
fi
echo "privacy-scan test: all passed"
