#!/usr/bin/env bash
# Build libtaily_android.so for Android arm64 (phones + TV boxes, real devices)
# and x86_64 (emulator), copying each into the Gradle app's jniLibs.
# Requires the Rust targets and the Android NDK.
#
#   rustup target add aarch64-linux-android x86_64-linux-android
#   ANDROID_NDK_HOME=/path/to/ndk/29.x ./android/build-rust.sh
#
# If ANDROID_NDK_HOME is unset, looks at ANDROID_HOME/ndk/*,
# ANDROID_SDK_ROOT/ndk/* and ~/.local/share/android-ndk/*.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# target triple → jniLibs ABI directory
TARGETS=(
  "aarch64-linux-android:arm64-v8a"
  "x86_64-linux-android:x86_64"
)

find_ndk() {
  if [[ -n "${ANDROID_NDK_HOME:-}" && -d "$ANDROID_NDK_HOME" ]]; then
    echo "$ANDROID_NDK_HOME"; return
  fi
  for ndk in "${ANDROID_NDK_HOME:-}" "$HOME/.local/share/android-ndk"/*; do
    if [[ -d "$ndk" ]]; then
      echo "$ndk"; return
    fi
  done
  for sdk in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" /opt/android-sdk "$HOME/.local/share/android-sdk"; do
    [[ -d "$sdk/ndk" ]] || continue
    # pick the newest complete NDK (must contain the llvm toolchain)
    for d in $(ls -1dt "$sdk"/ndk/*/ 2>/dev/null); do
      if [[ -x "$d/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang" ]]; then
        echo "${d%/}"; return
      fi
    done
  done
}

NDK="$(find_ndk)"
if [[ -z "$NDK" ]]; then
  echo "error: Android NDK not found (set ANDROID_NDK_HOME or install sdkmanager 'ndk;<ver>')" >&2
  exit 1
fi
export PATH="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin:$PATH"

cd "$ROOT"
for entry in "${TARGETS[@]}"; do
  TARGET="${entry%%:*}"
  ABI="${entry##*:}"
  cargo build --release -p taily-android --target "$TARGET"
  OUT="$ROOT/android/app/src/main/jniLibs/$ABI"
  mkdir -p "$OUT"
  cp "$ROOT/target/$TARGET/release/libtaily_android.so" "$OUT/"
  echo "built $OUT/libtaily_android.so"
done
