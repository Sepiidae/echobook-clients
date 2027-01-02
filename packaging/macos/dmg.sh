#!/usr/bin/env bash
# Make a drag-to-Applications disk image: dmg.sh <EchoBook.app> <out.dmg>
# Uses only hdiutil (ships with macOS). Signs the dmg with MACOS_SIGN_IDENTITY when it is set.
set -euo pipefail
APP="$1"; OUT="$2"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp -R "$APP" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$OUT"
hdiutil create -volname "EchoBook" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$OUT" >/dev/null
if [ -n "${MACOS_SIGN_IDENTITY:-}" ] && [ "$MACOS_SIGN_IDENTITY" != "-" ]; then
  codesign --force --timestamp --sign "$MACOS_SIGN_IDENTITY" "$OUT"
fi
echo "$OUT"
