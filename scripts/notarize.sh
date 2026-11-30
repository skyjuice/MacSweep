#!/usr/bin/env bash
# Build, sign, notarize and staple MacSweep.app + DMG.
# One-time setup (Apple ID app-specific password from appleid.apple.com):
#   xcrun notarytool store-credentials MacSuiteNotary --apple-id <id> --team-id <team>
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
NOTARY_PROFILE="${NOTARY_PROFILE:-MacSuiteNotary}"
APP_BUNDLE="$ROOT_DIR/target/bundle/MacSweep.app"
APP_ZIP="$ROOT_DIR/target/bundle/MacSweep-notarize.zip"

"$ROOT_DIR/scripts/bundle_app.sh"
codesign --verify --deep --strict --verbose=2 "$APP_BUNDLE"

echo "==> Notarizing MacSweep.app (profile: ${NOTARY_PROFILE})..."
rm -f "$APP_ZIP"
ditto -c -k --keepParent "$APP_BUNDLE" "$APP_ZIP"
xcrun notarytool submit "$APP_ZIP" --keychain-profile "$NOTARY_PROFILE" --wait
rm -f "$APP_ZIP"
xcrun stapler staple "$APP_BUNDLE"
spctl -a -vvv -t exec "$APP_BUNDLE"

echo "==> Building + notarizing DMG..."
DMG_OUT="$("$ROOT_DIR/scripts/build_dmg.sh" --skip-bundle | tail -n 1)"
xcrun notarytool submit "$DMG_OUT" --keychain-profile "$NOTARY_PROFILE" --wait
xcrun stapler staple "$DMG_OUT"
spctl -a -vvv -t open --context context:primary-signature "$DMG_OUT"
shasum -a 256 "$DMG_OUT" | tee "$ROOT_DIR/target/SHA256SUMS.txt"
