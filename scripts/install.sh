#!/usr/bin/env bash
# Build MacSweep.app, install it to /Applications and open it.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_SRC="$ROOT_DIR/target/bundle/MacSweep.app"
APP_DST="/Applications/MacSweep.app"

if [[ "${1:-}" != "--skip-build" ]]; then
  "$ROOT_DIR/scripts/bundle_app.sh"
fi

echo "==> Stopping any running MacSweep..."
pkill -f "MacSweep.app/Contents/MacOS/macsweep" 2>/dev/null || true
sleep 0.3

echo "==> Installing to $APP_DST..."
rm -rf "$APP_DST"
cp -R "$APP_SRC" "$APP_DST"
if ! codesign --verify --deep --strict "$APP_DST" >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_DST" >/dev/null 2>&1 || true
fi
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
"$LSREG" -u "$APP_SRC" >/dev/null 2>&1 || true
rm -rf "$APP_SRC"
"$LSREG" -f "$APP_DST" >/dev/null 2>&1 || true

open "$APP_DST"
echo "==> MacSweep installed to $APP_DST"
echo "    First launch: macOS asks whether MacSweep may use its Keychain items. Click 'Always Allow'."
echo "    The CLI keeps working too: $APP_DST/Contents/MacOS/macsweep --help"
