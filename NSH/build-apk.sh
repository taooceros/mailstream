#!/usr/bin/env bash
# Cross-compiles Mailstream's NSH front end (`aarch64-linux-android`) as `libnsh.so` and packages
# a signed arm64-v8a APK using Android NDK + SDK build-tools (no Gradle required).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NSH_DIR="$ROOT/NSH"
PROFILE="${1:-release}"

# Resolve signing config up front so missing keystore fails before a long cargo build.
# Default: shared out-of-repo keystore (~/.config/mailstream/android-signing.{jks,env}, chmod 600)
# so Mac and Linux produce identical APK signatures. Set ANDROID_USE_DEBUG_KEYSTORE=1 to opt in
# to a local-only debug keystore.
USE_DEBUG_KEYSTORE="${ANDROID_USE_DEBUG_KEYSTORE:-0}"
if [[ "$USE_DEBUG_KEYSTORE" == "1" ]]; then
  KEYSTORE="${ANDROID_DEBUG_KEYSTORE:-$HOME/.android/debug.keystore}"
  KEY_ALIAS="androiddebugkey"
  KEYSTORE_PASS="android"
  KEY_PASS="android"
else
  _env_ks="${ANDROID_KEYSTORE:-}"
  _env_alias="${ANDROID_KEY_ALIAS:-}"
  _env_ks_pass="${ANDROID_KEYSTORE_PASS:-}"
  _env_key_pass="${ANDROID_KEY_PASS:-}"
  SIGNING_DIR="${MAILSTREAM_ANDROID_SIGNING_DIR:-$HOME/.config/mailstream}"
  SIGNING_ENV="${ANDROID_SIGNING_ENV:-$SIGNING_DIR/android-signing.env}"
  if [[ -f "$SIGNING_ENV" ]]; then
    # shellcheck disable=SC1090
    source "$SIGNING_ENV"
  fi
  KEYSTORE="${_env_ks:-${ANDROID_KEYSTORE:-$SIGNING_DIR/android-signing.jks}}"
  KEY_ALIAS="${_env_alias:-${ANDROID_KEY_ALIAS:-mailstream-android}}"
  KEYSTORE_PASS="${_env_ks_pass:-${ANDROID_KEYSTORE_PASS:-}}"
  KEY_PASS="${_env_key_pass:-${ANDROID_KEY_PASS:-$KEYSTORE_PASS}}"
  if [[ ! -f "$KEYSTORE" || -z "$KEYSTORE_PASS" || -z "$KEY_ALIAS" ]]; then
    cat >&2 <<EOF
error: missing shared Android signing configuration.
  expected keystore: $KEYSTORE
  expected env file: $SIGNING_ENV

For a local-only build without the shared team key:
  ANDROID_USE_DEBUG_KEYSTORE=1 NSH/build-apk.sh $PROFILE
EOF
    exit 1
  fi
fi

sdk_roots() {
  for dir in \
    "${ANDROID_SDK_ROOT:-}" \
    "${ANDROID_HOME:-}" \
    "/opt/homebrew/share/android-commandlinetools" \
    "$HOME/Library/Android/sdk" \
    "$HOME/Android/Sdk"; do
    [[ -n "$dir" && -d "$dir" ]] && echo "$dir"
  done
}

find_ndk() {
  if [[ -n "${ANDROID_NDK_HOME:-}" && -d "$ANDROID_NDK_HOME" ]]; then
    echo "$ANDROID_NDK_HOME"; return
  fi
  local found=""
  while IFS= read -r root; do
    found="$(ls -d "$root"/ndk/* 2>/dev/null | sort -V | tail -n1 || true)"
    [[ -n "$found" ]] && { echo "$found"; return; }
  done < <(sdk_roots)
  found="$(ls -d /nix/store/*-android-sdk-ndk-*/libexec/android-sdk/ndk/* 2>/dev/null | sort -V | tail -n1 || true)"
  [[ -n "$found" ]] || { echo "error: ANDROID_NDK_HOME not set and no Android NDK found" >&2; exit 1; }
  echo "$found"
}

find_build_tools() {
  if [[ -n "${ANDROID_BUILD_TOOLS:-}" && -d "$ANDROID_BUILD_TOOLS" ]]; then
    echo "$ANDROID_BUILD_TOOLS"; return
  fi
  local found=""
  while IFS= read -r root; do
    found="$(ls -d "$root"/build-tools/* 2>/dev/null | sort -V | tail -n1 || true)"
    [[ -n "$found" ]] && { echo "$found"; return; }
  done < <(sdk_roots)
  found="$(ls -d /nix/store/*-android-sdk-build-tools-*/libexec/android-sdk/build-tools/* 2>/dev/null | sort -V | tail -n1 || true)"
  [[ -n "$found" ]] || { echo "error: ANDROID_BUILD_TOOLS not set and no build-tools found" >&2; exit 1; }
  echo "$found"
}

find_android_jar() {
  if [[ -n "${ANDROID_PLATFORM_JAR:-}" && -f "$ANDROID_PLATFORM_JAR" ]]; then
    echo "$ANDROID_PLATFORM_JAR"; return
  fi
  local found=""
  while IFS= read -r root; do
    found="$(ls "$root"/platforms/android-*/android.jar 2>/dev/null | sort -V | tail -n1 || true)"
    [[ -n "$found" ]] && { echo "$found"; return; }
  done < <(sdk_roots)
  found="$(ls /nix/store/*-android-sdk-platforms-*/libexec/android-sdk/platforms/android-*/android.jar 2>/dev/null | sort -V | tail -n1 || true)"
  [[ -n "$found" ]] || { echo "error: ANDROID_PLATFORM_JAR not set and no android.jar found" >&2; exit 1; }
  echo "$found"
}

NDK="$(find_ndk)"
BUILD_TOOLS="$(find_build_tools)"
ANDROID_JAR="$(find_android_jar)"
if [[ "$(uname -s)" == "Darwin" ]]; then
  HOST_TAG="darwin-x86_64"
  # Match Xcode's macOS SDK for host proc-macros / build scripts (avoid CommandLineTools beta tapi mismatch).
  case "${SDKROOT:-}" in
    ""|/Library/Developer/CommandLineTools/*)
      sdk="$(xcrun --sdk macosx --show-sdk-path 2>/dev/null || true)"
      [[ -n "$sdk" ]] && export SDKROOT="$sdk"
      ;;
  esac
else
  HOST_TAG="linux-x86_64"
fi
TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/bin"
API_LEVEL=26
export CC_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android${API_LEVEL}-clang"
export CXX_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android${API_LEVEL}-clang++"
export AR_aarch64_linux_android="$TOOLCHAIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_AR="$AR_aarch64_linux_android"
ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384 -C link-arg=-Wl,--gc-sections"
if [[ -n "${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS:-}" ]]; then
  export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="$CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS $ANDROID_RUSTFLAGS"
else
  export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="$ANDROID_RUSTFLAGS"
fi

# Keep cargo build output outside ovnfs checkouts.
if [[ -z "${CARGO_TARGET_DIR:-}" ]]; then
  if [[ "$ROOT" == "$HOME/checkouts/"* ]]; then
    CHECKOUT_NAME="$(basename "$ROOT")"
    export CARGO_TARGET_DIR="$HOME/.cache/mailstream-checkouts/$CHECKOUT_NAME/nsh-android-target"
  else
    export CARGO_TARGET_DIR="$NSH_DIR/target"
  fi
fi

CARGO_FLAGS=(--manifest-path "$ROOT/Cargo.toml" -p mailstream-nsh-android --target aarch64-linux-android --lib)
if [[ "$PROFILE" == "release" ]]; then
  CARGO_FLAGS+=(--profile android-release)
  TARGET_PROFILE="android-release"
else
  TARGET_PROFILE="$PROFILE"
fi

echo "==> Building libnsh.so ($PROFILE, aarch64-linux-android)"
"$ROOT/scripts/capped" cargo build "${CARGO_FLAGS[@]}"

SO="$CARGO_TARGET_DIR/aarch64-linux-android/$TARGET_PROFILE/libnsh.so"
[[ -f "$SO" ]] || { echo "error: missing $SO" >&2; exit 1; }

# Locate nsh-platform-android's Java runtime sources from cargo metadata.
NSH_ANDROID_JAVA="$(python3 - "$ROOT" <<'PY'
import json, pathlib, subprocess, sys
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--manifest-path", f"{sys.argv[1]}/Cargo.toml", "--format-version", "1"],
    text=True,
))
for pkg in meta["packages"]:
    if pkg["name"] == "nsh-platform-android":
        print(pathlib.Path(pkg["manifest_path"]).parent / "java")
        sys.exit(0)
sys.exit("error: nsh-platform-android not found in cargo metadata")
PY
)"
[[ -d "$NSH_ANDROID_JAVA" ]] || { echo "error: missing $NSH_ANDROID_JAVA" >&2; exit 1; }

OUT_DIR="$CARGO_TARGET_DIR/apk-$PROFILE"
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/classes" "$OUT_DIR/gen" "$OUT_DIR/res" "$OUT_DIR/stage/lib/arm64-v8a"

DEPS_CACHE="${MAILSTREAM_ANDROID_DEPS_DIR:-$HOME/.cache/mailstream-android-deps/fcm-24.1.1}"
GOOGLE_SERVICES="${ANDROID_GOOGLE_SERVICES_JSON:-$HOME/.config/mailstream/google-services.json}"
GS_ARGS=()
if [[ -f "$GOOGLE_SERVICES" ]]; then
  GS_ARGS=(--google-services "$GOOGLE_SERVICES")
fi

echo "==> Preparing Firebase Cloud Messaging dependencies (cached in $DEPS_CACHE)"
python3 "$ROOT/AndroidPoc/fetch-fcm-deps.py" \
  --cache-dir "$DEPS_CACHE" \
  --out-dir "$OUT_DIR" \
  --base-manifest "$NSH_DIR/android/AndroidManifest.xml" \
  --app-id dev.mailstream.nsh \
  ${GS_ARGS[@]+"${GS_ARGS[@]}"}

echo "==> Compiling Android and Firebase resources with aapt2"
"$BUILD_TOOLS/aapt2" compile --dir "$ROOT/AndroidPoc/android/res" -o "$OUT_DIR/res/app-res.zip"
AAR_RES_CACHE="$DEPS_CACHE/compiled-res"
mkdir -p "$AAR_RES_CACHE"
RES_ZIPS=("$OUT_DIR/res/app-res.zip")
while IFS= read -r res_dir; do
  [[ -n "$res_dir" ]] || continue
  if [[ "$res_dir" == "$OUT_DIR/"* ]]; then
    zip_out="$OUT_DIR/res/gs-res.zip"
    "$BUILD_TOOLS/aapt2" compile --dir "$res_dir" -o "$zip_out"
  else
    key="$(basename "$res_dir")"
    zip_out="$AAR_RES_CACHE/$key.zip"
    if [[ ! -f "$zip_out" ]]; then
      "$BUILD_TOOLS/aapt2" compile --dir "$res_dir" -o "$zip_out"
    fi
  fi
  RES_ZIPS+=("$zip_out")
done < <(python3 -c 'import json, sys; print("\n".join(json.load(open(sys.argv[1]))["res_dirs"]))' "$OUT_DIR/fcm-deps.json")

EXTRA_PKGS="$(python3 -c 'import json, sys; print(":".join(json.load(open(sys.argv[1]))["extra_packages"]))' "$OUT_DIR/fcm-deps.json")"

echo "==> Linking merged AndroidManifest.xml and resources with aapt2"
LINK_ARGS=(
  -I "$ANDROID_JAR"
  --manifest "$OUT_DIR/AndroidManifest.xml"
  --min-sdk-version "$API_LEVEL"
  --target-sdk-version 35
  --auto-add-overlay
  --java "$OUT_DIR/gen"
  -o "$OUT_DIR/unaligned.apk"
)
if [[ -n "$EXTRA_PKGS" ]]; then
  LINK_ARGS+=(--extra-packages "$EXTRA_PKGS")
fi
"$BUILD_TOOLS/aapt2" link "${LINK_ARGS[@]}" "${RES_ZIPS[@]}"

FCM_JARS=()
while IFS= read -r jar; do
  [[ -n "$jar" ]] && FCM_JARS+=("$jar")
done < <(python3 -c 'import json, sys; print("\n".join(json.load(open(sys.argv[1]))["jars"]))' "$OUT_DIR/fcm-deps.json")
FCM_CP="$(IFS=:; echo "${FCM_JARS[*]}")"

echo "==> Compiling nsh-platform-android Java runtime, Mailstream Android helpers, and generated R.java"
JAVA_SRCS=()
while IFS= read -r jf; do
  [[ -n "$jf" ]] && JAVA_SRCS+=("$jf")
done < <(find "$NSH_ANDROID_JAVA" "$NSH_DIR/android/java" "$OUT_DIR/gen" -name '*.java' | sort)
javac --release 11 -classpath "$ANDROID_JAR:$FCM_CP" -d "$OUT_DIR/classes" "${JAVA_SRCS[@]}"

echo "==> Dexing app and Firebase Messaging classes with d8"
D8_FLAGS=(--min-api "$API_LEVEL" --lib "$ANDROID_JAR" --output "$OUT_DIR/stage")
if [[ "$PROFILE" == "release" ]]; then
  D8_FLAGS+=(--release)
fi
CLASS_FILES=()
while IFS= read -r cf; do
  [[ -n "$cf" ]] && CLASS_FILES+=("$cf")
done < <(find "$OUT_DIR/classes" -name '*.class' | sort)
"$BUILD_TOOLS/d8" "${D8_FLAGS[@]}" "${CLASS_FILES[@]}" "${FCM_JARS[@]}"
cp "$SO" "$OUT_DIR/stage/lib/arm64-v8a/libnsh.so"

echo "==> Packing classes.dex and lib/arm64-v8a/libnsh.so"
python3 - "$OUT_DIR/unaligned.apk" "$OUT_DIR/stage" <<'PY'
import pathlib, sys, zipfile

apk_path = pathlib.Path(sys.argv[1])
stage = pathlib.Path(sys.argv[2])
with zipfile.ZipFile(apk_path, "a", compression=zipfile.ZIP_DEFLATED) as zf:
    for p in sorted(stage.rglob("*")):
        if p.is_file():
            arc = p.relative_to(stage).as_posix()
            compression = zipfile.ZIP_STORED if arc.endswith(".so") else zipfile.ZIP_DEFLATED
            zf.write(p, arc, compress_type=compression)
PY

echo "==> Aligning APK with zipalign (16 KB page alignment for .so)"
"$BUILD_TOOLS/zipalign" -f -P 16 4 "$OUT_DIR/unaligned.apk" "$OUT_DIR/aligned.apk"

if [[ "$USE_DEBUG_KEYSTORE" == "1" && ! -f "$KEYSTORE" ]]; then
  mkdir -p "$(dirname "$KEYSTORE")"
  keytool -genkeypair -v \
    -keystore "$KEYSTORE" \
    -storepass android \
    -keypass android \
    -alias androiddebugkey \
    -keyalg RSA \
    -keysize 2048 \
    -validity 10000 \
    -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi

FINAL_APK="$OUT_DIR/mailstream-nsh-arm64-$PROFILE.apk"
echo "==> Signing APK with apksigner (alias: $KEY_ALIAS, keystore: $KEYSTORE)"
MAILSTREAM_KS_PASS="$KEYSTORE_PASS" MAILSTREAM_KEY_PASS="$KEY_PASS" \
  "$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-pass env:MAILSTREAM_KS_PASS \
    --key-pass env:MAILSTREAM_KEY_PASS \
    --ks-key-alias "$KEY_ALIAS" \
    --out "$FINAL_APK" \
    "$OUT_DIR/aligned.apk"

echo "==> Verifying APK"
"$BUILD_TOOLS/apksigner" verify --verbose --print-certs "$FINAL_APK"
"$BUILD_TOOLS/zipalign" -c -P 16 -v 4 "$FINAL_APK" | tail -n 5
"$TOOLCHAIN/llvm-readelf" -l "$SO" | grep -E 'LOAD' | head -n 6
"$BUILD_TOOLS/aapt2" dump badging "$FINAL_APK" | awk 'NR<=16'
ls -lh "$SO" "$FINAL_APK"
