#!/usr/bin/env bash
#
# package-macos.sh — build, bundle, sign, notarize and package Tentakit for macOS.
#
#   ./scripts/package-macos.sh <version>        e.g. ./scripts/package-macos.sh v0.1.0
#
# Produces in dist/:
#   Tentakit-<version>-macos-universal.dmg      drag-to-Applications installer
#   tentakit-<version>-macos-universal.tar.gz   the bare universal CLI binary
#
# The whole pipeline is credential-optional and runs the same locally and in CI:
#
#   * No $MACOS_SIGNING_IDENTITY  -> an UNSIGNED .app/.dmg/.tar.gz are still built.
#   * With a signing identity     -> the bundle and the bare binary are codesigned
#                                     with a hardened runtime + secure timestamp.
#   * With notarization creds      -> the app and dmg are notarized and stapled.
#
# Notarization credentials — set ONE of these flows (checked in this order):
#   NOTARY_PROFILE                                  notarytool keychain profile
#   NOTARY_KEY_ID + NOTARY_ISSUER_ID + NOTARY_KEY_FILE   App Store Connect API key
#   NOTARY_APPLE_ID + NOTARY_PASSWORD + NOTARY_TEAM_ID    Apple ID app-specific pw
#
# PACKAGE_DRY_RUN=1 prints every command (including the exact codesign/notarytool
# invocations) without executing anything — set the signing/notary env vars too
# to eyeball the commands they'd produce before the first real run.
set -euo pipefail

# --- args -------------------------------------------------------------------

VERSION="${1:-}"
if [[ -z "$VERSION" ]]; then
  echo "usage: $0 <version>   e.g. $0 v0.1.0" >&2
  exit 2
fi
VERSION_NUM="${VERSION#v}"        # Info.plist versions must be numeric (no 'v')

DRY_RUN="${PACKAGE_DRY_RUN:-0}"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"
macos="$repo/assets/macos"
dist="$repo/dist"
cd "$repo"

APP_NAME="Tentakit"
APP="$dist/$APP_NAME.app"
UNIVERSAL="$dist/tentakit"
TARBALL="$dist/tentakit-$VERSION-macos-universal.tar.gz"
DMG="$dist/$APP_NAME-$VERSION-macos-universal.dmg"
NOTARIZE_ZIP="$dist/$APP_NAME-notarize.zip"

# --- logging / dry-run ------------------------------------------------------

step() { printf '\n\033[1;34m==>\033[0m %s\n' "$*"; }
info() { printf '    %s\n' "$*"; }
warn() { printf '\033[1;33m[warn]\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[error]\033[0m %s\n' "$*" >&2; exit 1; }

# A plain, greppable success banner for the signing/notarization outcomes the
# CI credentials-test run verifies from the logs. Skipped in dry-run, where the
# commands only print and nothing actually succeeds.
ok() { [[ "$DRY_RUN" == "1" ]] || printf '== %s ==\n' "$*"; }

# Run a command, or print it verbatim under PACKAGE_DRY_RUN.
run() {
  if [[ "$DRY_RUN" == "1" ]]; then
    printf '    [dry-run]'; printf ' %q' "$@"; printf '\n'
  else
    "$@"
  fi
}

# Generate the versioned Info.plist from the template.
write_plist() { # <dest>
  if [[ "$DRY_RUN" == "1" ]]; then
    echo "    [dry-run] sed 's/__VERSION__/$VERSION_NUM/g' $macos/Info.plist.template > $1"
  else
    sed "s/__VERSION__/$VERSION_NUM/g" "$macos/Info.plist.template" > "$1"
  fi
}

# --- credential detection ---------------------------------------------------

SIGN_IDENTITY="${MACOS_SIGNING_IDENTITY:-}"
SIGNED=0
[[ -n "$SIGN_IDENTITY" ]] && SIGNED=1

notary_args=(); notary_args_display=(); notary_ready=0; notary_flow=""
if [[ -n "${NOTARY_PROFILE:-}" ]]; then
  notary_args=(--keychain-profile "$NOTARY_PROFILE")
  notary_args_display=(--keychain-profile "$NOTARY_PROFILE")
  notary_ready=1; notary_flow="keychain profile '$NOTARY_PROFILE'"
elif [[ -n "${NOTARY_KEY_ID:-}" && -n "${NOTARY_ISSUER_ID:-}" && -n "${NOTARY_KEY_FILE:-}" ]]; then
  notary_args=(--key "$NOTARY_KEY_FILE" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID")
  notary_args_display=("${notary_args[@]}")
  notary_ready=1; notary_flow="App Store Connect API key ($NOTARY_KEY_ID)"
elif [[ -n "${NOTARY_APPLE_ID:-}" && -n "${NOTARY_PASSWORD:-}" && -n "${NOTARY_TEAM_ID:-}" ]]; then
  notary_args=(--apple-id "$NOTARY_APPLE_ID" --password "$NOTARY_PASSWORD" --team-id "$NOTARY_TEAM_ID")
  notary_args_display=(--apple-id "$NOTARY_APPLE_ID" --password '****' --team-id "$NOTARY_TEAM_ID")
  notary_ready=1; notary_flow="Apple ID ($NOTARY_APPLE_ID)"
fi

# Submit for notarization, wait, then staple. Failures are loud but NON-FATAL
# by default so an Apple-service hiccup never blocks a release — the artifact
# ships signed-but-unnotarized. Set NOTARY_STRICT=1 to make failures fatal.
notarize() { # <submit_path> <staple_path> <label>
  local submit="$1" staple="$2" label="$3"
  if [[ "$notary_ready" != "1" ]]; then
    warn "No notarization credentials set — skipping notarize + staple of $label."
    return 0
  fi
  step "Notarizing $label via $notary_flow"
  if [[ "$DRY_RUN" == "1" ]]; then
    echo "    [dry-run] xcrun notarytool submit $submit ${notary_args_display[*]} --wait"
    echo "    [dry-run] xcrun stapler staple $staple"
    return 0
  fi
  local out sid
  if ! out="$(xcrun notarytool submit "$submit" "${notary_args[@]}" --wait 2>&1)"; then
    echo "$out" >&2
    notary_failed "notarytool submit failed for $label"
    return 0
  fi
  echo "$out"
  sid="$(awk '/^ *id:/{print $2; exit}' <<<"$out")"
  # notarytool exits 0 even when the status is Invalid — check it explicitly.
  if ! grep -q 'status: Accepted' <<<"$out"; then
    warn "Notarization was NOT Accepted for $label (submission id: ${sid:-unknown})."
    if [[ -n "$sid" ]]; then
      warn "Fetching the notarization log:"
      xcrun notarytool log "$sid" "${notary_args[@]}" >&2 || true
    fi
    notary_failed "notarization rejected for $label"
    return 0
  fi
  ok "notarization Accepted: $label (submission id: ${sid:-unknown})"
  xcrun stapler staple "$staple"
  ok "staple OK: $label"
}

# Loud, greppable failure banner; fatal only under NOTARY_STRICT=1.
notary_failed() {
  warn "== notarization FAILED: $1 =="
  if [[ "${NOTARY_STRICT:-0}" == "1" ]]; then
    die "NOTARY_STRICT=1 — treating notarization failure as fatal"
  fi
  warn "== continuing WITHOUT notarization — artifact will be signed but not stapled =="
  warn "== users may need to right-click -> Open on first launch =="
}

# --- summary ----------------------------------------------------------------

step "Packaging $APP_NAME $VERSION"
info "signing:      $([[ $SIGNED == 1 ]] && echo "yes ($SIGN_IDENTITY)" || echo 'no (UNSIGNED build)')"
info "notarization: $([[ $notary_ready == 1 ]] && echo "yes — $notary_flow" || echo 'no (not configured)')"
info "dry-run:      $([[ $DRY_RUN == 1 ]] && echo 'yes — nothing will be executed' || echo 'no')"
[[ $SIGNED == 0 ]] && warn "Building an UNSIGNED app — Gatekeeper will block it without a right-click → Open."

# --- 1. build universal binary ---------------------------------------------

step "Building release binaries (aarch64 + x86_64)"
run rustup target add aarch64-apple-darwin x86_64-apple-darwin
run cargo build --release --target aarch64-apple-darwin
run cargo build --release --target x86_64-apple-darwin

step "Creating universal binary"
run mkdir -p "$dist"
run lipo -create \
  "$repo/target/aarch64-apple-darwin/release/tentakit" \
  "$repo/target/x86_64-apple-darwin/release/tentakit" \
  -output "$UNIVERSAL"
run lipo -info "$UNIVERSAL"

# --- 2. assemble the .app bundle -------------------------------------------

if [[ ! -f "$macos/Tentakit.icns" ]]; then
  step "Icon $macos/Tentakit.icns missing — regenerating"
  run "$here/make-icns.sh"
fi

step "Assembling $APP_NAME.app"
run rm -rf "$APP"
run mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
run cp "$UNIVERSAL" "$APP/Contents/MacOS/tentakit"
run chmod +x "$APP/Contents/MacOS/tentakit"
run cp "$macos/Tentakit.icns" "$APP/Contents/Resources/Tentakit.icns"
write_plist "$APP/Contents/Info.plist"
run plutil -lint "$APP/Contents/Info.plist"

# --- 3. sign ----------------------------------------------------------------

if [[ $SIGNED == 1 ]]; then
  step "Signing $APP_NAME.app"
  # Single Mach-O executable inside the bundle — no --deep required.
  run codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP"
  run codesign --verify --strict --verbose=2 "$APP"
  ok "codesign OK: $APP_NAME.app"
fi

# --- 4. notarize + staple the app (needs a signed, hardened bundle) --------

if [[ $SIGNED == 1 && $notary_ready == 1 ]]; then
  step "Zipping app for notarization"
  run rm -f "$NOTARIZE_ZIP"
  run ditto -c -k --keepParent "$APP" "$NOTARIZE_ZIP"
  notarize "$NOTARIZE_ZIP" "$APP" "$APP_NAME.app"
  run rm -f "$NOTARIZE_ZIP"
elif [[ $SIGNED == 1 ]]; then
  warn "Signed but no notarization creds — the .app is signed but not notarized."
fi

# --- 5. build, sign, notarize the DMG --------------------------------------

step "Building DMG (staple happens after the app is notarized)"
staging="$(mktemp -d)"
trap 'rm -rf "$staging"' EXIT
run cp -R "$APP" "$staging/"
run ln -s /Applications "$staging/Applications"
run rm -f "$DMG"
run hdiutil create -volname "$APP_NAME" -srcfolder "$staging" -ov -format UDZO "$DMG"
run hdiutil verify "$DMG"

if [[ $SIGNED == 1 ]]; then
  step "Signing DMG"
  run codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG"
  ok "codesign OK: $(basename "$DMG")"
fi
if [[ $SIGNED == 1 && $notary_ready == 1 ]]; then
  notarize "$DMG" "$DMG" "$(basename "$DMG")"
fi

# --- 6. sign + package the bare CLI binary ---------------------------------

if [[ $SIGNED == 1 ]]; then
  step "Signing bare CLI binary"
  # Shipped in the tarball, signed but NOT stapled — Gatekeeper verifies a bare
  # binary's notarization online rather than from a stapled ticket.
  run codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$UNIVERSAL"
  ok "codesign OK: bare tentakit binary"
fi

step "Packaging tarball"
run tar -C "$dist" -czf "$TARBALL" tentakit

# --- done -------------------------------------------------------------------

step "Done"
if [[ $DRY_RUN == 1 ]]; then
  info "Dry run — no artifacts were written."
else
  info "DMG:     $DMG"
  info "Tarball: $TARBALL"
  info "App:     $APP"
  # One greppable summary line for the CI credentials-test run.
  if [[ $SIGNED == 1 && $notary_ready == 1 ]]; then
    ok "macOS package signed + notarized"
  elif [[ $SIGNED == 1 ]]; then
    ok "macOS package signed (NOT notarized)"
  else
    ok "macOS package UNSIGNED"
  fi
fi
