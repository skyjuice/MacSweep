#!/usr/bin/env bash
# Build target/bundle/MacSweep.app (same recipe as MacMouse: release binary, iconutil icon, Info.plist, signing).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="MacSweep"
BIN_NAME="macsweep"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -n 1)"
BUNDLE_DIR="$ROOT_DIR/target/bundle/${APP_NAME}.app"
CONTENTS_DIR="$BUNDLE_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"
ICONSET_DIR="$ROOT_DIR/target/bundle/${APP_NAME}.iconset"
BASE_PNG="$ROOT_DIR/target/bundle/${APP_NAME}_1024.png"

if [[ "${1:-}" != "--skip-build" ]]; then
  echo "==> Building release binary..."
  cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"
fi

echo "==> Assembling ${BUNDLE_DIR}..."
rm -rf "$BUNDLE_DIR" "$ICONSET_DIR" "$BASE_PNG"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR" "$ICONSET_DIR"
cp "$ROOT_DIR/target/release/$BIN_NAME" "$MACOS_DIR/$BIN_NAME"
chmod +x "$MACOS_DIR/$BIN_NAME"

echo "==> Rendering Liquid Glass app icon..."
# Squircle (n=5) with an emerald→sapphire glass gradient, soft rim light, and a white envelope
# with a small sweep sparkle. Same icon family as MacMouse / MacBar.
python3 - "$BASE_PNG" <<'PYEOF'
import math, struct, sys, zlib
out, N = sys.argv[1], 1024
def clamp(v, a=0.0, b=1.0): return a if v < a else b if v > b else v
def smooth(e0, e1, x):
    t = clamp((x - e0) / (e1 - e0)); return t * t * (3 - 2 * t)
def sd_box(px, py, bx, by, r):
    qx, qy = abs(px) - bx + r, abs(py) - by + r
    return math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - r
def sd_seg(px, py, ax, ay, bx, by):
    pax, pay, bax, bay = px - ax, py - ay, bx - ax, by - ay
    h = clamp((pax * bax + pay * bay) / (bax * bax + bay * bay))
    return math.hypot(pax - bax * h, pay - bay * h)
raw = bytearray()
for y in range(N):
    raw.append(0)
    ny = y * 2 / (N - 1) - 1
    for x in range(N):
        nx = x * 2 / (N - 1) - 1
        r = (abs(nx / 0.86) ** 5 + abs(ny / 0.86) ** 5) ** 0.2
        a = 1 - smooth(0.985, 1.0, r)
        if a <= 0:
            raw += b"\0\0\0\0"; continue
        t = clamp((nx + ny) * 0.5 + 0.5)
        c0, c1 = (16, 185, 129), (37, 99, 235)
        col = [c0[i] * (1 - t) + c1[i] * t for i in range(3)]
        glow = math.exp(-((nx + 0.35) ** 2 + (ny + 0.45) ** 2) * 3.2) * 0.35
        rim = smooth(0.90, 0.985, r) * 0.30 * clamp(-ny + 0.2)
        col = [c + (255 - c) * (glow + rim) for c in col]
        # envelope
        d = sd_box(nx, ny + 0.02, 0.44, 0.31, 0.07)
        env_fill = 1 - smooth(-0.004, 0.004, d)
        flap = min(sd_seg(nx, ny, -0.40, -0.25, 0.0, 0.06), sd_seg(nx, ny, 0.40, -0.25, 0.0, 0.06))
        line = 1 - smooth(0.022, 0.030, flap)
        if env_fill > 0:
            w = (250, 252, 255)
            col = [col[i] * (1 - env_fill) + w[i] * env_fill for i in range(3)]
            inside = 1 - smooth(-0.04, -0.03, d)
            l = line * inside
            col = [col[i] * (1 - l) + c1[i] * l * 0.85 + 30 * l for i in range(3)]
        # sparkle (top-right)
        sx, sy = nx - 0.50, ny + 0.50
        sp = (abs(sx) ** 0.5 + abs(sy) ** 0.5) ** 2
        spark = 1 - smooth(0.10, 0.13, sp)
        col = [c * (1 - spark) + 255 * spark for c in col]
        raw += bytes([int(clamp(c / 255) * 255) for c in col] + [int(a * 255)])
def chunk(t, d): return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", N, N, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + chunk(b"IEND", b"")
open(out, "wb").write(png)
PYEOF

for sz in 16 32 128 256 512; do
  sips -z $sz $sz "$BASE_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  if [[ "$sz2" -eq 1024 ]]; then cp "$BASE_PNG" "$ICONSET_DIR/icon_${sz}x${sz}@2x.png"
  else sips -z $sz2 $sz2 "$BASE_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}@2x.png" >/dev/null; fi
done
/usr/bin/iconutil -c icns "$ICONSET_DIR" -o "$RESOURCES_DIR/AppIcon.icns"
rm -rf "$ICONSET_DIR" "$BASE_PNG"

cat > "$CONTENTS_DIR/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleDisplayName</key><string>${APP_NAME}</string>
    <key>CFBundleExecutable</key><string>${BIN_NAME}</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundleIdentifier</key><string>com.skyjuice.macsweep</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>${APP_NAME}</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${VERSION}</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST

SIGN_IDENTITY="${APPLE_SIGN_IDENTITY:-}"
if [[ -z "$SIGN_IDENTITY" ]]; then
  SIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -n 1 || true)"
fi
if [[ -n "$SIGN_IDENTITY" ]]; then
  echo "==> Signing with Developer ID + Hardened Runtime (${SIGN_IDENTITY})..."
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$MACOS_DIR/$BIN_NAME"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$BUNDLE_DIR"
else
  echo "==> Ad-hoc signing (no Developer ID Application certificate found)..."
  codesign --force --deep --sign - "$BUNDLE_DIR" >/dev/null 2>&1 || true
fi

echo "==> Built ${BUNDLE_DIR}"
ls -lh "$MACOS_DIR/$BIN_NAME" "$RESOURCES_DIR/AppIcon.icns"
