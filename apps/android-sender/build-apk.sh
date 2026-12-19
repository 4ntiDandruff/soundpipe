#!/usr/bin/env bash
set -euo pipefail

APP_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$APP_DIR/../.." && pwd)"
OUT_DIR="$REPO_ROOT/target/dist"
OUT_APK="$OUT_DIR/soundpipe-sender-android-arm64.apk"

ANDROID_SDK="${ANDROID_HOME:-/opt/Android/Sdk}"
BUILD_TOOLS="${ANDROID_BUILD_TOOLS:-34.0.0}"
NDK_DIR="${ANDROID_NDK_HOME:-$ANDROID_SDK/ndk/r27c}"
NDK_BIN="$NDK_DIR/toolchains/llvm/prebuilt/linux-x86_64/bin"

AAPT2="$ANDROID_SDK/build-tools/$BUILD_TOOLS/aapt2"
D8="$ANDROID_SDK/build-tools/$BUILD_TOOLS/d8"
ZIPALIGN="$ANDROID_SDK/build-tools/$BUILD_TOOLS/zipalign"
APKSIGNER="$ANDROID_SDK/build-tools/$BUILD_TOOLS/apksigner"
ANDROID_JAR="$ANDROID_SDK/platforms/android-34/android.jar"
if [ -n "${SOUNDPIPE_OPUS_LIB_DIR:-}" ]; then
    OPUS_LIB_DIR="$SOUNDPIPE_OPUS_LIB_DIR"
elif [ -f "$REPO_ROOT/target/android-deps/arm64-v8a/libopus.a" ]; then
    OPUS_LIB_DIR="$REPO_ROOT/target/android-deps/arm64-v8a"
else
    OPUS_LIB_DIR="$HOME/.local/share/soundpipe-android-deps/arm64-v8a"
fi

SIGNING_ENV="${SIGNING_ENV:-$HOME/.config/soundpipe/android-signing.env}"
if [ -f "$SIGNING_ENV" ]; then
    # shellcheck disable=SC1090
    source "$SIGNING_ENV"
fi

KEYSTORE="${KEYSTORE_PATH:-$HOME/.config/soundpipe/android-release.keystore}"
KEYSTORE_PASS="${KEYSTORE_PASS:-}"
KEY_ALIAS="${KEY_ALIAS:-soundpipe}"

WORK_DIR="$(mktemp -d /tmp/soundpipe-apk-build.XXXXXX)"
cleanup() {
    rm -rf "$WORK_DIR" "$OUT_APK.idsig" 2>/dev/null || true
}
trap cleanup EXIT

echo "[*] 1. Verify & compile Android WebView UI (Tailwind v4 Standalone)..."
python3 "$APP_DIR/assets/ui/scripts/check_ui.py"

echo "[*] 2. Build Rust JNI libsoundpipe_android.so (arm64-v8a)..."
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
(
    cd "$REPO_ROOT"
    CARGO_INCREMENTAL=0 \
    SOUNDPIPE_OPUS_LIB_DIR="$OPUS_LIB_DIR" \
    CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_BIN/aarch64-linux-android29-clang" \
    CARGO_TARGET_AARCH64_LINUX_ANDROID_AR="$NDK_BIN/llvm-ar" \
    CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android29-clang" \
    AR_aarch64_linux_android="$NDK_BIN/llvm-ar" \
    RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" \
    cargo build --release --target aarch64-linux-android -p soundpipe-android-jni
)

mkdir -p "$WORK_DIR/res_flat" "$WORK_DIR/gen" "$WORK_DIR/classes" "$WORK_DIR/dex" "$WORK_DIR/native/lib/arm64-v8a" "$OUT_DIR"
cp "$REPO_ROOT/target/aarch64-linux-android/release/libsoundpipe_android.so" \
   "$WORK_DIR/native/lib/arm64-v8a/libsoundpipe_android.so"
"$NDK_BIN/llvm-strip" --strip-unneeded "$WORK_DIR/native/lib/arm64-v8a/libsoundpipe_android.so"

echo "[*] 3. Compile Android resources with aapt2..."
"$AAPT2" compile --dir "$APP_DIR/res" -o "$WORK_DIR/res_flat/res.zip"

echo "[*] 4. Link resources & assets into base unsigned APK..."
# Stage clean assets excluding build-only scripts/ and input.css
mkdir -p "$WORK_DIR/assets/ui/css" "$WORK_DIR/assets/ui/js" "$WORK_DIR/assets/ui/vendor"
cp "$APP_DIR/assets/ui/index.html" "$WORK_DIR/assets/ui/index.html"
cp "$APP_DIR/assets/ui/css/app.css" "$WORK_DIR/assets/ui/css/app.css"
cp "$APP_DIR/assets/ui/js/i18n.js" "$WORK_DIR/assets/ui/js/i18n.js"
cp "$APP_DIR/assets/ui/js/app.js" "$WORK_DIR/assets/ui/js/app.js"
cp "$APP_DIR/assets/ui/vendor/alpine.min.js" "$WORK_DIR/assets/ui/vendor/alpine.min.js"

"$AAPT2" link \
    -o "$WORK_DIR/unsigned.apk" \
    -I "$ANDROID_JAR" \
    --manifest "$APP_DIR/AndroidManifest.xml" \
    -A "$WORK_DIR/assets" \
    --java "$WORK_DIR/gen" \
    --min-sdk-version 29 \
    --target-sdk-version 34 \
    --auto-add-overlay \
    "$WORK_DIR/res_flat/res.zip"

echo "[*] 5. Compile Java sources..."
find "$WORK_DIR/gen" "$APP_DIR/src" -name "*.java" > "$WORK_DIR/java_sources.txt"
javac -source 8 -target 8 -Xlint:-options -encoding UTF-8 -Xlint:unchecked \
    -cp "$ANDROID_JAR" \
    -d "$WORK_DIR/classes" \
    @"$WORK_DIR/java_sources.txt"

echo "[*] 6. Dex classes with d8 (min-api 29)..."
find "$WORK_DIR/classes" -name "*.class" > "$WORK_DIR/class_files.txt"
"$D8" --release --min-api 29 --lib "$ANDROID_JAR" --output "$WORK_DIR/dex" @"$WORK_DIR/class_files.txt"

echo "[*] 7. Package classes.dex and uncompressed arm64-v8a .so into APK..."
(cd "$WORK_DIR/dex" && zip -q "$WORK_DIR/unsigned.apk" classes.dex)
(cd "$WORK_DIR/native" && zip -q -0 "$WORK_DIR/unsigned.apk" lib/arm64-v8a/libsoundpipe_android.so)

echo "[*] 8. Page-align APK with zipalign -p 4..."
"$ZIPALIGN" -f -p 4 "$WORK_DIR/unsigned.apk" "$WORK_DIR/aligned.apk"
"$ZIPALIGN" -c -p 4 "$WORK_DIR/aligned.apk"

echo "[*] 9. Sign APK with apksigner..."
if [ ! -f "$KEYSTORE" ]; then
    mkdir -p "$(dirname "$KEYSTORE")"
    if [ -z "$KEYSTORE_PASS" ]; then
        KEYSTORE_PASS="$(openssl rand -hex 16)"
        cat <<SIGN > "$SIGNING_ENV"
KEYSTORE_PATH="$KEYSTORE"
KEYSTORE_PASS="$KEYSTORE_PASS"
KEY_ALIAS="$KEY_ALIAS"
SIGN
        chmod 600 "$SIGNING_ENV"
    fi
    keytool -genkeypair -noprompt \
        -keystore "$KEYSTORE" \
        -alias "$KEY_ALIAS" \
        -keyalg RSA -keysize 2048 -validity 10000 \
        -dname "CN=SoundPipe, OU=Megapass, O=Megapass Intra Solusindo, L=Sidoarjo, C=ID" \
        -storepass "$KEYSTORE_PASS" -keypass "$KEYSTORE_PASS"
    chmod 600 "$KEYSTORE"
fi
if [ -z "$KEYSTORE_PASS" ]; then
    echo "[!] KEYSTORE_PASS must be provided via environment or $SIGNING_ENV" >&2
    exit 1
fi

"$APKSIGNER" sign \
    --ks "$KEYSTORE" \
    --ks-key-alias "$KEY_ALIAS" \
    --ks-pass "pass:$KEYSTORE_PASS" \
    --key-pass "pass:$KEYSTORE_PASS" \
    --out "$OUT_APK" \
    "$WORK_DIR/aligned.apk"

"$APKSIGNER" verify --verbose "$OUT_APK" | grep -E "Verifies|Verified using"
echo "[+] BUILD COMPLETE: $OUT_APK"
ls -lh "$OUT_APK"
