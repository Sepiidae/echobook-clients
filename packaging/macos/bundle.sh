#!/usr/bin/env bash
# Build EchoBook.app from a compiled binary: bundle.sh <binary> <version> <out-dir>
# The icon is generated (packaging/macos/make_icon.py) and cached in assets/EchoBook.icns.
set -euo pipefail
BIN="$1"; VERSION="$2"; OUT="$3"
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$HERE/../.."
ICNS="$ROOT/assets/EchoBook.icns"
if [ ! -f "$ICNS" ]; then
  work="$(mktemp -d)"; set="$work/EchoBook.iconset"; mkdir "$set"
  python3 "$HERE/make_icon.py" "$work/icon.png"
  for s in 16 32 128 256 512; do
    sips -z $s $s "$work/icon.png" --out "$set/icon_${s}x${s}.png" >/dev/null
    sips -z $((s*2)) $((s*2)) "$work/icon.png" --out "$set/icon_${s}x${s}@2x.png" >/dev/null
  done
  iconutil -c icns "$set" -o "$ICNS"
  rm -rf "$work"
fi
APP="$OUT/EchoBook.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/echobook"
cp "$ICNS" "$APP/Contents/Resources/EchoBook.icns"
sed "s/__VERSION__/$VERSION/g" "$HERE/Info.plist" > "$APP/Contents/Info.plist"
# Signing: ad-hoc by default (MACOS_SIGN_IDENTITY unset or "-"), which is not notarised, so
# users approve the first launch. Set MACOS_SIGN_IDENTITY to a Developer ID identity to sign with
# the hardened runtime and a secure timestamp (needed for notarisation).
IDENTITY="${MACOS_SIGN_IDENTITY:--}"
if [ "$IDENTITY" = "-" ]; then
  codesign --force --deep --sign - "$APP" >/dev/null
else
  codesign --force --deep --options runtime --timestamp --sign "$IDENTITY" "$APP" >/dev/null
fi
codesign --verify --deep --strict "$APP"
echo "$APP"
