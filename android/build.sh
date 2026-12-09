#!/usr/bin/env bash
# Build Memrium Blink for the phone without Gradle: aapt2 packs the manifest and resources, javac and d8 the code, the
# key of ../../android signs it; cargo builds the photo core (../core) for the phone.
#   source android/env-local.sh && blink/android/build.sh [--install]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
cd "$here"
api=30
out="$here/build"
rm -rf "$out"
mkdir -p "$out/apk/lib/arm64-v8a" "$out/classes"
# the photo core: the burst merge (the rustup toolchain needs `rustup target add aarch64-linux-android` once)
bin="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$bin/aarch64-linux-android${api}-clang"
(cd ../core && cargo build --release --target aarch64-linux-android --lib)
cp ../core/target/aarch64-linux-android/release/libblink_core.so "$out/apk/lib/arm64-v8a/"
"$BUILD_TOOLS/aapt2" compile --dir res -o "$out/res.zip"
"$BUILD_TOOLS/aapt2" link -o "$out/base.apk" -I "$ANDROID_JAR" --manifest AndroidManifest.xml "$out/res.zip"
javac -nowarn -source 11 -target 11 -classpath "$ANDROID_JAR" -d "$out/classes" $(find java -name '*.java')
java -cp "$BUILD_TOOLS/lib/d8.jar" com.android.tools.r8.D8 --release --min-api $api --lib "$ANDROID_JAR" \
    --output "$out/apk" $(find "$out/classes" -name '*.class')
(cd "$out/apk" && zip -qr "$out/base.apk" classes.dex lib)
"$BUILD_TOOLS/zipalign" -p -f 4 "$out/base.apk" "$out/aligned.apk"
ks="$here/../../android/debug.keystore"
java -jar "$BUILD_TOOLS/lib/apksigner.jar" sign --ks "$ks" --ks-pass pass:android --out "$out/blink.apk" "$out/aligned.apk"
ls -la "$out/blink.apk"
if [ "${1:-}" = "--install" ]; then
    adb install -r "$out/blink.apk"
    adb shell am start -n ua.memrium.blink/.BlinkActivity
fi
