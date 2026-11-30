#!/usr/bin/env bash
# Build a signed drag-to-Applications disk image: MacSweep-v<version>-<arch>.dmg
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -n 1)"
ARCH="$(uname -m)"
APP_SRC="$ROOT_DIR/target/bundle/MacSweep.app"
STAGE_DIR="$ROOT_DIR/target/dmg-stage"
DMG_OUT="$ROOT_DIR/target/MacSweep-v${VERSION}-${ARCH}.dmg"

if [[ "${1:-}" != "--skip-bundle" ]]; then
  "$ROOT_DIR/scripts/bundle_app.sh"
fi

rm -rf "$STAGE_DIR" "$DMG_OUT"
mkdir -p "$STAGE_DIR"
cp -R "$APP_SRC" "$STAGE_DIR/MacSweep.app"
ln -s /Applications "$STAGE_DIR/Applications"
hdiutil create -volname "MacSweep" -srcfolder "$STAGE_DIR" -ov -format UDZO "$DMG_OUT" >/dev/null
rm -rf "$STAGE_DIR"

SIGN_IDENTITY="${APPLE_SIGN_IDENTITY:-}"
if [[ -z "$SIGN_IDENTITY" ]]; then
  SIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -n 1 || true)"
fi
if [[ -n "$SIGN_IDENTITY" ]]; then
  echo "==> Signing disk image with ${SIGN_IDENTITY}..."
  codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG_OUT"
fi
echo "$DMG_OUT"
