# Emulator E2E — F1 (surface capture) + F3 (emulator test)

Date: 2026-12-22. Emulator: `taily-test` (Android 11 / API 30, google_apis x86_64,
320x640 @ 160 dpi, `-gpu swiftshader_indirect`, KVM).

## Artifacts in this directory

| file | what |
|---|---|
| `emulator.log` | emulator console output |
| `01-mainactivity.png` | Taily MainActivity before hosting |
| `02-projection-dialog.png` | Android "Start recording or casting with Taily?" dialog |
| `03-host-running.png` | host running |
| `04-before-input.png`, `05-after-input.png` | screen before/after injected HOME event |
| `taily-view-0..4.ppm` | 5 fresh decoded frames from `taily watch --headless` |
| `ppm-stats.txt` | brightness stats for the 5 PPMs |
| `watch.log`, `watch.rc` | controller output (rc=0, 5 frames) |
| `inject.log`, `inject.rc` | input example output (`connected`, `sent 4`) |
| `status-*.json` | `/api/status` snapshots |
| `logcat-start.txt` | caps JSON showing `"capturePipeline":"surface"` |
| `resumed-after-input.txt` | resumed activity after input = NexusLauncher (HOME) |
| `screencap-diff.txt` | 99.9% pixels changed between before/after screenshots |
| `run_session.sh` | host-side helper (signaling TCP proxy + guest UDP port sniff/redir + relay) |
| `udp_relay.py` | UDP relay for guest ICE port -> host loopback alias |
| `ppm_stats.py` | PPM mean brightness / non-black fraction |

## Exact commands (as run)

```sh
# 1. SDK components into user sdk root (user-owned; /opt sdkmanager crashed on root-owned lock)
yes | /opt/android-sdk/cmdline-tools/latest/bin/sdkmanager --sdk_root=$HOME/.local/share/android-sdk --licenses
/opt/android-sdk/cmdline-tools/latest/bin/sdkmanager --sdk_root=$HOME/.local/share/android-sdk \
  "system-images;android-30;google_apis;x86_64" "emulator" "platform-tools" "cmdline-tools;latest"

# 2. AVD
export ANDROID_SDK_ROOT=$HOME/.local/share/android-sdk ANDROID_HOME=$HOME/.local/share/android-sdk
echo no | $ANDROID_SDK_ROOT/cmdline-tools/latest/bin/avdmanager create avd \
  -n taily-test -k "system-images;android-30;google_apis;x86_64" --force

# 3. Boot headless
ANDROID_AVD_HOME=$HOME/.android/avd nohup $ANDROID_SDK_ROOT/emulator/emulator \
  -avd taily-test -no-window -no-audio -gpu swiftshader_indirect -no-boot-anim -no-snapshot -wipe-data \
  > android/emulator-test/emulator.log 2>&1 &
adb wait-for-device   # then poll sys.boot_completed == 1 (~20 s)

# 4. Build both ABIs + APK
ANDROID_NDK_HOME=$HOME/.local/share/android-ndk/30.0.16248370 ./android/build-rust.sh
# -> app/src/main/jniLibs/arm64-v8a/libtaily_android.so
#    app/src/main/jniLibs/x86_64/libtaily_android.so
cd android && ./gradlew assembleDebug --offline
cp app/build/outputs/apk/debug/app-debug.apk ../dist/Taily-debug-arm64.apk
# APK contains: lib/arm64-v8a/libtaily_android.so, lib/x86_64/libtaily_android.so

# 5. Install + grants + launch
ADB=$HOME/.local/share/android-sdk/platform-tools/adb
$ADB install -r dist/Taily-debug-arm64.apk
$ADB shell settings put secure enabled_accessibility_services net.taily/net.taily.AccessibilityInputService
$ADB shell settings put secure accessibility_enabled 1
$ADB shell am start -n net.taily/.MainActivity
# UI taps (320x640 screen, coordinates from screencap + tesseract OCR):
$ADB shell input tap 100 384    # "Start host" button
$ADB shell input tap 249 466    # "Start now" in MediaProjection consent dialog
# (uiautomator dump bounds: button2 Cancel [140,442][206,490], button1 Start now [206,442][292,490])
$ADB forward tcp:18080 tcp:8080

# 6. Host status
curl -s http://127.0.0.1:18080/api/status
# -> {"ok":true,...,"codec":"h264","encodedFrames":55,"rawFrames":0,...}  (surface pipeline)

# 7. Controller from host machine (helper starts socat TCP proxy on 192.168.2.9:18081
#    and bridges the guest ICE UDP port; see "Networking workaround" below)
timeout 45 android/emulator-test/run_session.sh android/emulator-test/watch.log \
  ./target/release/taily watch --headless http://192.168.2.9:18081
# -> "session taily-1 established" + /tmp/taily-view-0..4.ppm, rc=0
python3 android/emulator-test/ppm_stats.py android/emulator-test/taily-view-*.ppm

# 8. Input injection (example sends MouseMove center, left click, HOME button)
$ADB exec-out screencap -p > android/emulator-test/04-before-input.png
timeout 30 android/emulator-test/run_session.sh android/emulator-test/inject.log \
  ./target/release/examples/inject http://192.168.2.9:18081
# status: inputEvents 0 -> 4, inputApplied 0 -> 4
$ADB exec-out screencap -p > android/emulator-test/05-after-input.png
$ADB shell dumpsys activity activities | grep ResumedActivity
# -> com.google.android.apps.nexuslauncher/.NexusLauncherActivity (HOME pressed)
```

## Results

- **F1 pipeline**: caps JSON shows `"capturePipeline":"surface"`; logcat confirms
  `nativeStart`. `rawFrames` stays `0` while `encodedFrames` grows
  (55 frames in 4.4 s after host start; `videoFrames` 41 in 15.9 s after a
  controller session) — no CPU RGBA→I420 loop on the capture thread.
  CPU path remains selectable with `"capturePipeline":"cpu"` in caps JSON.
- **F3 video E2E**: PASS — 5 fresh PPMs (320x640, P6, 614 400 bytes each),
  mean brightness **236.14/255**, **100.0%** non-black pixels.
- **F3 input E2E**: PASS — 4 input events delivered (`inputEvents: 4`) and
  handled by `AccessibilityInputService` (`inputApplied: 4`); injected
  HOME changed the resumed activity to the launcher; screenshots differ on
  **204550/204800 (99.9%)** pixels.
- **`cargo test --workspace`**: 75 passed, 1 ignored.

## Networking workaround (emulator user-mode net)

The emulator's user-mode network (`10.0.2.15`) is only reachable through the
emulator's slirp NAT, and `adb forward` is TCP-only. So a host-side controller
cannot dial the guest's ephemeral ICE UDP port directly. The test helper solves
this without touching the host config:

1. `socat` TCP proxy on the host LAN IP (`192.168.2.9:18081 -> 127.0.0.1:18080`)
   so the controller connects via a non-loopback signaling URL and its ICE
   candidate is `192.168.2.9:<port>` (guest can reach the host LAN IP via slirp).
2. Discover the guest host's ephemeral UDP port from guest `/proc/net/udp`
   (`0F02000A:PORT`), add `adb emu redir add udp:P:P` (maps host
   `127.0.0.1:P` -> guest `10.0.2.15:P`), add host loopback alias
   `sudo ip addr add 10.0.2.15/32 dev lo`, and run `udp_relay.py`
   (`10.0.2.15:P <-> 127.0.0.1:P`) so the guest's advertised host candidate
   `10.0.2.15:P` is reachable from the host.

`linux/examples/inject.rs` is the tiny Rust controller example used for input
injection (`MouseMove` center, left click, `MouseButton{btn:1}` = HOME).

## Bugs found/fixed while making the E2E pass

1. `HostRuntime` pump thread held the engine mutex across its blocking UDP poll
   with no gap -> `/api/status` and `nativeStatus` starved/deadlocked on the
   emulator. Fix: sleep 1 ms outside the lock per pump iteration.
2. `JniInputCallback::on_input` called `FindClass("net/taily/TailyHost")` from a
   native-attached pump thread (bootstrap class loader) -> fatal
   `ClassNotFoundException` on first input. Fix: cache a `GlobalRef` to the
   class obtained from the Java thread in `nativeStart`, clear pending exceptions.
3. `AnnexB.toAnnexB` assumed AVCC 4-byte length-prefixed NALs; MediaCodec on the
   emulator emits already start-coded Annex-B, so the parser corrupted every
   AU. Fix: pass start-coded buffers through unchanged.
4. Controller never learned the video `Mid` (str0m emits `MediaAdded` only on
   the offerer/host side), so `request_video_keyframe()` always failed with
   `NoVideoMedia` and no PLI was sent -> controller stayed stuck on P-frames
   (`dsNoParamSets`). Fix: learn `video_mid` from the first `MediaData` event.
