#!/usr/bin/env bash
# Build the .deb, .rpm and AppImage from a release binary.
# Usage: build.sh <binary> <version> <outdir>      (needs nfpm and appimagetool on PATH)
set -euo pipefail
bin=$(realpath "$1"); version=${2#v}; out=$(realpath -m "$3")
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/stage"
cp "$bin" "$work/stage/echobook"
python3 "$here/../macos/make_icon.py" "$work/stage/echobook.png"

# nfpm wants a SemVer-ish version; a tag like 1.2.3-rc.1 becomes 1.2.3~rc.1 in deb/rpm.
export VERSION=${version/-/\~} ARCH=amd64
cp "$here/nfpm.yaml" "$here/echobook.desktop" "$work/"
sed -i "s#\.\./\.\./LICENSE#$here/../../LICENSE#" "$work/nfpm.yaml"
(cd "$work" && nfpm package -p deb -t "$out/echobook_${version}_amd64.deb" -f nfpm.yaml)
(cd "$work" && ARCH=x86_64 nfpm package -p rpm -t "$out/echobook-${version}.x86_64.rpm" -f nfpm.yaml)

# AppImage: the host provides the GL, xkbcommon and ALSA libraries.
app="$work/EchoBook.AppDir"
mkdir -p "$app/usr/bin" "$app/usr/share/applications"
cp "$work/stage/echobook" "$app/usr/bin/echobook"
cp "$here/echobook.desktop" "$app/usr/share/applications/"
cp "$here/echobook.desktop" "$work/stage/echobook.png" "$app/"
ln -s usr/bin/echobook "$app/AppRun"
ARCH=x86_64 appimagetool --appimage-extract-and-run "$app" "$out/EchoBook-${version}-x86_64.AppImage"
