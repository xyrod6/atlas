#!/usr/bin/env bash
# Builds Atlas.app and puts it into the Applications folder.
#
#   scripts/install.sh [--local-identity] [--yes] [--dry-run]
#
#   --local-identity  sign with a certificate of your own, "Atlas Local Signing" (made once, after asking),
#                     so that macOS keeps Atlas' permissions when you build it again
#   --yes             replace an installed Atlas, and quit it if it runs, without asking
#   --dry-run         only say what would happen; nothing is built or changed
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh disable=SC1091
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

APPS="/Applications"
APP="$APPS/Atlas.app"
BUNDLE_ID="io.github.xyrod6.atlas"
IDENTITY="Atlas Local Signing"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"
BUILT="${CARGO_TARGET_DIR:-$ROOT/src-tauri/target}/release/bundle/macos/Atlas.app"
ENTITLEMENTS="$ROOT/scripts/atlas.entitlements"

yes=0
dry=0
local_identity=0
for arg in "$@"; do
  case "$arg" in
    --yes) yes=1 ;;
    --dry-run) dry=1 ;;
    --local-identity) local_identity=1 ;;
    *) die "unknown option '$arg' (use: scripts/install.sh [--local-identity] [--yes] [--dry-run])" ;;
  esac
done

# Runs a command that changes something; with --dry-run it is only shown.
run() {
  if [ "$dry" = 1 ]; then
    say "  would run: $*"
  else
    "$@"
  fi
}

# The fingerprint of our own certificate, or nothing. No other certificate is looked at.
identity_hash() {
  security find-certificate -c "$IDENTITY" -Z "$KEYCHAIN" 2>/dev/null | awk '/^SHA-1 hash:/ { print $3; exit }' || true
}

create_identity() {
  cat <<TEXT

A local certificate lets macOS recognise Atlas after every new build. Exactly this will happen:
  1. A new key and a self-signed code-signing certificate named "$IDENTITY" are made (valid 10 years).
  2. Both are added to your login keychain ($KEYCHAIN), for /usr/bin/codesign to use.
  3. The temporary files are deleted. No other keychain item is changed, and nothing is marked as trusted.
When it signs, macOS asks whether codesign may use the key. Type your password and choose "Allow", each
time. Do not choose "Always Allow": then every program on this Mac could sign itself as Atlas with
that key, without a question, and macOS would give it the permissions of Atlas.
To undo all this, delete "$IDENTITY" in the Keychain Access app.

TEXT
  if [ "$dry" = 1 ]; then
    say "  would ask, and then make the certificate"
    return 0
  fi
  confirm "Make this certificate?" ||
    die "no certificate was made. To install without one, leave out --local-identity."
  (
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    cat >"$tmp/certificate.cnf" <<CNF
[req]
prompt = no
distinguished_name = name
x509_extensions = usage
[name]
CN = $IDENTITY
[usage]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF
    # macOS' own openssl: the keychain cannot read the files of newer ones.
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$tmp/certificate.cnf" \
      -keyout "$tmp/key.pem" -out "$tmp/certificate.pem" 2>/dev/null
    # A one-time password for the file that carries key and certificate into the keychain.
    password="$(/usr/bin/openssl rand -hex 16)"
    /usr/bin/openssl pkcs12 -export -name "$IDENTITY" -inkey "$tmp/key.pem" -in "$tmp/certificate.pem" \
      -out "$tmp/identity.p12" -passout "pass:$password"
    security import "$tmp/identity.p12" -k "$KEYCHAIN" -P "$password" -T /usr/bin/codesign >/dev/null
  )
  say "The certificate is in your login keychain."
}

# Programs, libraries and bundles inside the app, the innermost first. The main program is signed with the app.
nested_code() {
  [ -d "$1/Contents" ] || return 0
  find "$1/Contents" -depth \( -type f -o -name '*.app' -o -name '*.framework' -o -name '*.xpc' \) |
    while IFS= read -r item; do
      [ "$item" != "$1/Contents/MacOS/Atlas" ] || continue
      if [ -d "$item" ]; then
        printf '%s\n' "$item"
      else
        case "$(file -b "$item")" in *Mach-O*) printf '%s\n' "$item" ;; esac
      fi
    done
}

# Signs everything with the hardened runtime. Without it, another program could start Atlas with its own code
# loaded into it (DYLD_INSERT_LIBRARIES) and use the permissions you gave to Atlas.
sign_app() {
  local app="$1" signer="$2" item
  while IFS= read -r item; do
    run codesign --force --options runtime --sign "$signer" "$item" || return 1
  done < <(nested_code "$app")
  run codesign --force --options runtime --entitlements "$ENTITLEMENTS" \
    --identifier "$BUNDLE_ID" --sign "$signer" "$app"
}

app_is_running() { pgrep -f "^$APP/Contents/MacOS/" >/dev/null 2>&1; }

# Everything that needs an answer comes before the long build.
if [ "$dry" = 1 ]; then
  say "Dry run: nothing is built or changed."
else
  if ! command -v pnpm >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1 || [ ! -d "$ROOT/node_modules" ]; then
    die "something is missing. Run ./scripts/setup.sh first."
  fi
  [ -w "$APPS" ] || die "you may not write to $APPS. Use an administrator account."
fi

if [ -e "$APP" ]; then
  installed="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Contents/Info.plist" 2>/dev/null || true)"
  [ "$installed" = "$BUNDLE_ID" ] ||
    die "$APP is a different app, not this Atlas. Rename or move it, then run this again."
  if [ "$dry" = 1 ]; then
    say "$APP is already there: would ask before replacing it (--yes does not ask)."
  elif [ "$yes" = 0 ]; then
    confirm "$APP is already there. Replace it?" || die "nothing was changed."
  fi
fi

signer="$(identity_hash)"
if [ -n "$signer" ]; then
  say "Atlas will be signed with your certificate \"$IDENTITY\"."
elif [ "$local_identity" = 1 ]; then
  create_identity
  if [ "$dry" = 1 ]; then
    signer="$IDENTITY"
  else
    signer="$(identity_hash)"
    [ -n "$signer" ] || die "the certificate \"$IDENTITY\" was not found after making it."
  fi
else
  signer="-"
  say ""
  say "Note: macOS ties the Accessibility, Screen Recording and Microphone permissions to the signature of an app, and"
  say "without a certificate every new build has another one. If you build Atlas again from time to time, use"
  say "'./scripts/install.sh --local-identity': then you allow them only once."
  say ""
fi

say "Building Atlas. The first time this takes a while."
# Only the certificate chosen above signs: signing settings from your shell are left out.
unset APPLE_SIGNING_IDENTITY APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD
leave_out_paths
cd "$ROOT"
# Never with the feature dev-tools: that one accepts typed requests and is for testing only.
run pnpm tauri build --bundles app
[ "$dry" = 1 ] || [ -d "$BUILT" ] || die "the build finished, but there is no app at $BUILT."

sign_app "$BUILT" "$signer" ||
  die "signing failed. If the message names your certificate, delete \"$IDENTITY\" in Keychain Access and run this again with --local-identity."
run codesign --verify --strict --deep "$BUILT"

if app_is_running; then
  if [ "$dry" = 1 ]; then
    say "Atlas is running: would ask before quitting it (--yes does not ask)."
  elif [ "$yes" = 0 ]; then
    confirm "Atlas is running. Quit it now?" ||
      die "Atlas was left running and nothing was replaced. Quit it from its menu bar icon, then run this again."
  fi
  run osascript -e "tell application id \"$BUNDLE_ID\" to quit" || true
  if [ "$dry" = 0 ]; then
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      app_is_running || break
      sleep 1
    done
    app_is_running && die "Atlas did not quit. Quit it from its menu bar icon, then run this again."
  fi
fi

# Copy next to the old app first and swap, so a failed copy leaves the old one as it was.
if [ "$dry" = 1 ]; then
  say "  would copy $BUILT to $APP"
else
  staging="$(mktemp -d "$APPS/.atlas-install.XXXXXX")"
  if ! ditto "$BUILT" "$staging/Atlas.app"; then
    rm -rf "$staging"
    die "copying to $APPS failed. Nothing was replaced."
  fi
  if [ -e "$APP" ]; then
    mv "$APP" "$staging/previous.app"
  fi
  if ! mv "$staging/Atlas.app" "$APP"; then
    die "could not put the new app in place. The old one is in $staging/previous.app."
  fi
  rm -rf "$staging"
fi

say ""
if [ "$dry" = 1 ]; then
  say "Atlas would then be at $APP."
else
  say "Done. Atlas is at $APP."
fi
say "Next: open it (open \"$APP\") and follow the setup."
if [ "$signer" = "-" ]; then
  say "Was there an Atlas on this Mac before? macOS has forgotten its permissions, although they still look switched on."
else
  say "Was Atlas signed differently before? Then macOS has forgotten its permissions, although they still look switched on."
fi
say "To repair that, open System Settings > Privacy & Security. In Accessibility and in Screen & System Audio Recording,"
say "choose Atlas, remove it with the - button, and add it again with +. macOS asks about the microphone by itself."
say ""
say "How the app is signed (\"runtime\" among the flags means the hardened runtime is on):"
run codesign -d --entitlements - -v "$APP"
