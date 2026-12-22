# Taily Android peer (host-first, no root)

Kotlin app (`net.taily`) + Rust `taily-android` crate (`libtaily_android.so`).
The Rust half owns the str0m host session and the HTTP signalling server
(shared `taily_core::http_server`, same `/api/auth` `/api/offer` `/api/status`
endpoints as `taily-hostd`). Kotlin owns MediaProjection capture, MediaCodec
HEVC (H.264 fallback) encoding, and Accessibility-based input injection.

## Layout

- `rust/` — crate `taily-android` (`engine.rs`, `runtime.rs`, `config.rs`, `jni_bridge.rs`)
- `app/` — Gradle AGP app, minSdk 24, targetSdk 34, arm64-v8a + x86_64
  - `MainActivity` (phone), `TvActivity` (leanback/D-pad, TV banner)
  - `HostService` (foreground service, `mediaProjection` type)
  - `ScreenCaptureEncoder` (VirtualDisplay → MediaCodec input Surface by default,
    zero CPU copy; `"capturePipeline":"cpu"` selects the ImageReader RGBA_8888
    → CPU RGBA→I420 reference path; Annex-B NALs → `nativePushEncoded`)
  - `AccessibilityInputService` (tap/swipe/drag, D-pad, global actions, text;
    counts handled events via `TailyHost.nativeNoteInputApplied`)
  - `TailyHost` (JNI facade: `nativeStart(capsJson)`, `nativeStop`,
    `nativePushFrame(buffer,w,h,stride)`, `nativePushEncoded(nals,isKey)`,
    `nativeStatus`, `nativeTakeKeyframeRequest`, `nativeNoteInputApplied`,
    callback `nativeOnInput(bytes)`)
  - `InputEventCodec` (decodes the `taily-core` binary input framing)
- `build-rust.sh` — builds `libtaily_android.so` for `aarch64-linux-android`
  and `x86_64-linux-android` and copies them to
  `app/src/main/jniLibs/{arm64-v8a,x86_64}/`
- `emulator-test/` — headless emulator E2E harness + evidence (`run_session.sh`,
  `udp_relay.py`, `ppm_stats.py`, PPM frames, screenshots, logs)

## Build

```sh
rustup target add aarch64-linux-android
# NDK: sdkmanager "ndk;30.0.16248370"  (or set ANDROID_NDK_HOME)
ANDROID_NDK_HOME="$HOME/Android/Sdk/ndk/30.0.16248370" ./android/build-rust.sh
cd android && ./gradlew assembleDebug
# apk: android/app/build/outputs/apk/debug/app-debug.apk
```

Linker is configured in repo-root `.cargo/config.toml`
(`aarch64-linux-android24-clang`); `build-rust.sh` adds the NDK toolchain bin
to `PATH`. `android/local.properties` points Gradle at `/opt/android-sdk`.

## Enable steps on the device (one time each)

1. **Accessibility input** (no root):
   Settings → Accessibility → **Taily input** → On.
   CLI alternative:
   `adb shell settings put secure enabled_accessibility_services net.taily/net.taily.AccessibilityInputService`
   then `adb shell settings put secure accessibility_enabled 1`.
2. **MediaProjection consent** (per host session):
   open Taily → tap **Start host** (TV: focus **Start host** and press D-pad
   center) → accept the Android "Start recording or casting?" dialog.
   A foreground notification appears with **Stop**. Consent is requested per
   session on Android 14+.
3. On Android 13+ allow notifications so the foreground-service notification is visible.

Phone: `MainActivity`. TV: `TvActivity` (`LEANBACK_LAUNCHER`, banner in manifest).
Both use the same `HostService` behind them. Host URL is shown in the status
text: `http://<lan-ip>:<port>` (default port 8080, token optional).
Controllers connect by POSTing their SDP offer to `/api/offer`.

## Known stubs / limitations

- `nativePushFrame(buffer, w, h, stride)` validates/counts raw RGBA frames only;
  encoding is Kotlin-side (MediaCodec) and video reaches str0m through
  `nativePushEncoded(annex_b, is_keyframe)`. Rust never re-encodes.
- RGBA_8888 → I420 conversion is CPU (Kotlin loop) only on the `cpu` capture
  pipeline; the default `surface` pipeline feeds the VirtualDisplay straight
  into the MediaCodec input surface (GPU, zero copy, BT.709 output).
  HEVC hardware encoder is preferred, H.264 hardware fallback.
- `AccessibilityService` has no public key-dispatch API: D-pad/key injection
  tries hidden `AccessibilityService.dispatchKeyEvent` via reflection and
  otherwise falls back to swipe gestures / `performGlobalAction`
  (Back/Home/Recents). `InputEvent.Key.code` is passed through as an Android
  `KeyEvent` keycode.
- `InputEvent.Magnify` is ignored (pinch gesture later).
- Both `arm64-v8a` and `x86_64` (emulator) are built/packaged.
