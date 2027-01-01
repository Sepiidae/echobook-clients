#!/usr/bin/env bash
# Build the EchoBook Android APK (NativeActivity; no Gradle).
#
#   packaging/android/build-apk.sh [--debug] [ABI...]      ABIs: arm64-v8a (default), x86_64
#
# Needs: ANDROID_HOME (an SDK with build-tools and a platform), ANDROID_NDK_HOME, cargo-ndk, a JDK
# (javac, keytool) and the Rust targets aarch64-linux-android / x86_64-linux-android.
#
# The app is libechobook_mobile.so plus a small Java shim (packaging/android/java): javac compiles
# it against the platform's android.jar, d8 turns it into classes.dex, and both go in the APK
# beside the library. aapt2 compiles the manifest and resources.
#
# Signing: ANDROID_KEYSTORE (path), ANDROID_KEYSTORE_PASSWORD and optionally ANDROID_KEY_ALIAS
# (default "echobook"). Without them the APK is signed with the debug key
# (~/.android/debug.keystore, created if missing). --debug also marks the app debuggable, so
# `adb shell run-as com.sepiidae.echobook` works.
# Output: dist/echobook-android-<abi|universal>[-debug].apk
set -euo pipefail
cd "$(dirname "$0")/../.."
PROFILE=release
if [ "${1:-}" = "--debug" ]; then PROFILE=debug; shift; fi
ABIS=("$@"); [ ${#ABIS[@]} -eq 0 ] && ABIS=(arm64-v8a)
MIN_SDK=26
TARGET_SDK=35
PKG_DIR=packaging/android

: "${ANDROID_HOME:?set ANDROID_HOME}"; : "${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME}"
BT=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
PLATFORM=$(ls -d "$ANDROID_HOME"/platforms/android-* | sort -V | tail -1)
STRIP=$(ls "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin/llvm-strip | head -1)

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
IFS=. read -r MA MI PA <<<"${VERSION%%-*}"
VCODE=$((MA * 10000 + MI * 100 + PA))

OUT=target/android-apk; rm -rf "$OUT"; mkdir -p "$OUT/lib" dist
REL=(); [ "$PROFILE" = release ] && REL=(--release)
for abi in "${ABIS[@]}"; do
  case $abi in
    arm64-v8a) triple=aarch64-linux-android ;;
    x86_64) triple=x86_64-linux-android ;;
    *) echo "unknown ABI $abi" >&2; exit 1 ;;
  esac
  # CARGO_FLAGS: extra cargo flags (CI passes --locked).
  cargo ndk -t "$abi" -P "$MIN_SDK" rustc -p echobook-mobile --lib ${REL[@]+"${REL[@]}"} ${CARGO_FLAGS:-} --crate-type cdylib
  mkdir -p "$OUT/lib/$abi"
  "$STRIP" --strip-unneeded -o "$OUT/lib/$abi/libechobook_mobile.so" "target/$triple/$PROFILE/libechobook_mobile.so"
done

"$BT/aapt2" compile --dir "$PKG_DIR/res" -o "$OUT/res.zip"
DEBUG_MODE=(); [ "$PROFILE" = debug ] && DEBUG_MODE=(--debug-mode)
"$BT/aapt2" link -o "$OUT/base.apk" -I "$PLATFORM/android.jar" ${DEBUG_MODE[@]+"${DEBUG_MODE[@]}"} \
  --manifest "$PKG_DIR/AndroidManifest.xml" \
  --min-sdk-version "$MIN_SDK" --target-sdk-version "$TARGET_SDK" \
  --version-code "$VCODE" --version-name "$VERSION" "$OUT/res.zip"

# The Java shim.
mkdir -p "$OUT/classes"
javac --release 11 -Xlint:-options -Werror -classpath "$PLATFORM/android.jar" -d "$OUT/classes" \
  $(find "$PKG_DIR/java" -name '*.java')
"$BT/d8" --release --min-api "$MIN_SDK" --lib "$PLATFORM/android.jar" --output "$OUT" \
  $(find "$OUT/classes" -name '*.class')

(cd "$OUT" && zip -q -r base.apk lib classes.dex)
"$BT/zipalign" -f -P 16 4 "$OUT/base.apk" "$OUT/aligned.apk"

if [ -n "${ANDROID_KEYSTORE:-}" ]; then
  KS=$ANDROID_KEYSTORE; ALIAS=${ANDROID_KEY_ALIAS:-echobook}; PASS=${ANDROID_KEYSTORE_PASSWORD:?set ANDROID_KEYSTORE_PASSWORD}
else
  KS=$HOME/.android/debug.keystore; ALIAS=androiddebugkey; PASS=android
  if [ ! -f "$KS" ]; then
    mkdir -p "$(dirname "$KS")"
    keytool -genkeypair -keystore "$KS" -storepass android -keypass android -alias androiddebugkey \
      -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null
  fi
  echo "note: signing with the debug key" >&2
fi
NAME=universal; [ ${#ABIS[@]} -eq 1 ] && NAME=${ABIS[0]/-v8a/}
SUFFIX=; [ "$PROFILE" = debug ] && SUFFIX=-debug
APK=dist/echobook-android-$NAME$SUFFIX.apk
"$BT/apksigner" sign --ks "$KS" --ks-key-alias "$ALIAS" --ks-pass "pass:$PASS" --key-pass "pass:$PASS" --out "$APK" "$OUT/aligned.apk"
"$BT/apksigner" verify "$APK"
echo "$APK ($VERSION, versionCode $VCODE)"
