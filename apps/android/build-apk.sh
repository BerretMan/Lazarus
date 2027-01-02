#!/usr/bin/env bash
# Builds the Lazarus APK: ./build-apk.sh [debug|release]
# Requirements: SDK/NDK (~/Android/Sdk), cargo-ndk, Android rustup targets.
# Release: key ~/lazarus.jks, password in $LAZARUS_KS_PASS.
set -euo pipefail
MODE=${1:-debug}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Android/Sdk}
export ANDROID_NDK_HOME=${ANDROID_NDK_HOME:-$(ls -d "$ANDROID_HOME"/ndk/* | tail -1)}
BT=$ANDROID_HOME/build-tools/34.0.0

# Version: single source = [workspace.package] of the root Cargo.toml.
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -1)
[[ $VERSION =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)(-beta\.([0-9]+))?$ ]] \
  || { echo "Version “$VERSION” is invalid (expected X.Y.Z or X.Y.Z-beta.N)"; exit 1; }
# Increasing versionCode: X*1_000_000 + Y*10_000 + Z*100 + (N for a pre-release, 99 for the final one).
MAJ=${BASH_REMATCH[1]} MIN=${BASH_REMATCH[2]} PAT=${BASH_REMATCH[3]} PRE=${BASH_REMATCH[5]:-}
SUFFIX=${PRE:-99}
(( MIN < 100 && PAT < 100 && SUFFIX <= 99 )) && { [ -z "$PRE" ] || (( PRE < 99 )); } \
  || { echo "Version “$VERSION” is out of range for the versionCode"; exit 1; }
VERSION_CODE=$(( MAJ * 1000000 + MIN * 10000 + PAT * 100 + SUFFIX ))
echo "Lazarus $VERSION (versionCode $VERSION_CODE), mode $MODE"
OUT=$ROOT/target/apk/$MODE
rm -rf "$OUT" && mkdir -p "$OUT/lib"

FLAGS=(); [ "$MODE" = release ] && FLAGS+=(--release)
TARGETS=${LAZARUS_ABIS:-"arm64-v8a armeabi-v7a"}
NDK_T=(); for t in $TARGETS; do NDK_T+=(-t "$t"); done
# Separate folder: the PC build and the Android one can run at the same time.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target/android}
# 26 like minSdkVersion: libaaudio, the sound of videos, doesn't exist before.
(cd "$ROOT" && cargo ndk --platform 26 "${NDK_T[@]}" -o "$OUT/lib" build -p lazarus-android "${FLAGS[@]}")

# The video decoder is in C++: without this library next to ours, the app closes as soon as it opens.
SYSROOT=$(ls -d "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/sysroot/usr/lib | head -1)
for d in "$OUT"/lib/*/; do
  case $(basename "$d") in
    arm64-v8a) T=aarch64-linux-android ;;
    armeabi-v7a) T=arm-linux-androideabi ;;
    x86_64) T=x86_64-linux-android ;;
    *) echo "Unknown architecture: $d"; exit 1 ;;
  esac
  cp "$SYSROOT/$T/libc++_shared.so" "$d"
done

# Resources + manifest; `--java` generates R.java (resource identifiers) for the Java code.
mkdir -p "$OUT/gen" "$OUT/classes" "$OUT/dex"
"$BT/aapt2" compile --dir "$HERE/res" -o "$OUT/res.zip"
"$BT/aapt2" link -o "$OUT/base.apk" -I "$ANDROID_HOME/platforms/android-34/android.jar" \
  --manifest "$HERE/AndroidManifest.xml" "$OUT/res.zip" --auto-add-overlay --java "$OUT/gen" \
  --version-name "$VERSION" --version-code "$VERSION_CODE" --replace-version
# Java code (apps/android/java) → classes.dex, without Gradle: javac + d8.
javac -nowarn -Xlint:-options -source 8 -target 8 -encoding UTF-8 -bootclasspath "$ANDROID_HOME/platforms/android-34/android.jar:$BT/core-lambda-stubs.jar" \
  -d "$OUT/classes" $(find "$HERE/java" "$OUT/gen" -name '*.java')
"$BT/d8" --min-api 26 --lib "$ANDROID_HOME/platforms/android-34/android.jar" --output "$OUT/dex" $(find "$OUT/classes" -name '*.class')
(cd "$OUT/dex" && zip -q "$OUT/base.apk" classes.dex)

# Native libraries (uncompressed + aligned: required for a NativeActivity / minSdk≥23)
(cd "$OUT" && zip -q -r -0 base.apk lib)
"$BT/zipalign" -f -p 4 "$OUT/base.apk" "$OUT/aligned.apk"

if [ "$MODE" = release ]; then
  KS=${LAZARUS_KS:-$HOME/lazarus.jks}
  [ -f "$KS" ] || { echo "Key missing: keytool -genkey -v -keystore $KS -alias lazarus -keyalg RSA -keysize 2048 -validity 10000"; exit 1; }
  "$BT/apksigner" sign --ks "$KS" --ks-key-alias lazarus --ks-pass env:LAZARUS_KS_PASS --out "$OUT/lazarus.apk" "$OUT/aligned.apk"
else
  KS=$HOME/.android/debug.keystore
  if [ ! -f "$KS" ]; then
    mkdir -p "$(dirname "$KS")"
    # Some keytools (CI) return a non-zero code although the key is written: the file is what counts.
    keytool -genkey -keystore "$KS" -alias androiddebugkey -storepass android -keypass android -keyalg RSA -keysize 2048 \
      -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1 || true
    [ -f "$KS" ] || { echo "Couldn't create the debug key ($KS)"; exit 1; }
  fi
  "$BT/apksigner" sign --ks "$KS" --ks-pass pass:android --out "$OUT/lazarus.apk" "$OUT/aligned.apk"
fi
echo "APK: $OUT/lazarus.apk"
