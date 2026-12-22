# Plan: Taily — TailRemote fork, Rust, bidirectional

## Objective
Fork TailRemote into a zero-bloat Rust remote-control stack: **any combination of Android/Linux hosts and Android/Linux/Web clients**. MVP = Linux controls Android TV (mixy) + Android phone, no root.

## Context
- Upstream TailRemote (AGPL-3.0): 0.5 MB C11 host + `TailRTC` (custom C WebRTC: HW HEVC/H.264, Opus, datachannels, congestion control), browser viewers. Hosts: macOS/Win/Linux; viewers: browsers + native apps.
- We invert and generalize: **peers, not fixed roles**. Any peer can host (stream + receive input) or control. Primary use: Linux ↔ Android (mixy TV, phone).
- Repo dir currently empty — clone first.

## Scope
**In (MVP):**
1. Rust shared core (`str0m` WebRTC, protocol, event model) — single crate reused everywhere.
2. Android host + Linux controller (Linux → Android control, no root).
3. Linux host + Android controller in the same binary symmetry (bidirectional).
4. Linux daemon portable: systemd unit **optional**, plain binary + `--user`/background mode works without it; `x86_64` glibc **and musl** static builds (`x86_64-unknown-linux-musl`).

**Out (phase 2+):** web client (WASM str0m + HW-decode path), iOS, macOS/Win, file transfer, root/ADB input paths.

## Architecture

```
core/ (Rust, no_std-friendly where possible)
  - str0m WebRTC transport, signaling, congestion control
  - protocol: capabilities exchange, keyframe req, input events
    (key, rel/abs pointer, scroll, D-pad, IME text), codec neg (HEVC/H.264)
  - host trait + controller trait → peers declare both at handshake
platforms:
  linux/ (Rust)
    - capture: X11 **and** Wayland (first-class, not fallback):
        X11: XShm/XGetImage capture + XTest input injection
        Wayland: PipeWire/portal capture + libei/uinput input
    - encode:  VA-API/VAAPI-NVENC via vaapi crates (HW), H.264/HEVC
    - decode:  VA-API; ffmpeg-next allowed as fallback only
    - runtime: systemd unit shipped but optional; pure binary + tokio
  android/ (Kotlin shell, thin; Rust core via JNI/NDK)
    - capture: MediaProjection / VirtualDisplay
    - encode:  MediaCodec HW HEVC (H.264 fallback)
    - input:   AccessibilityService (no root)
    - decode:  MediaCodec (Android-as-controller / TV-viewing-Linux)
  web/ (phase 2): WASM str0m client, browser HEVC decode
signaling: Tailscale MagicDNS HTTPS or LAN; no cloud relay
```

## Rust strategy
- **str0m confirmed** as transport (Rust-native, lean, datachannels + RTP).
- Pure-Rust first; C deps only where unavoidable (libva/FFmpeg fallback). musl static build is the **preferred** target (goal, not fallback): runs anywhere Linux — no systemd, no glibc, containers, Alpine. GUI-under-musl feasibility (PipeWire/VAAPI/X11 client libs) verified at P4 step 0 before locking the build matrix; if HW libs resist, musl ships headless core + GUI stays glibc.
- Protocol: JSON during development → postcard binary once stable.

## Steps
1. Clone upstream; inventory `tailrtc/` + `shared/` for protocol/reference; keep AGPL attribution.
2. `core` crate: peer handshake (host+controller caps), input event model, codec neg.
3. Linux peer (both roles): PipeWire capture + VA-API encode; uinput/libei input receive; VA-API decode + iced/egui viewer + headless CLI (`taily watch`, `taily devices`, `taily serve`).
4. Android peer: Kotlin shell + Rust core JNI; host first (MVP), controller decode second.
5. Musl + glibc CI builds; optional systemd unit file only.
6. Bidirectional smoke tests: linux↔linux, linux↔android both directions.
7. Benchmark (below), then QoL pass, packaging (APK, cargo-dist, AUR).

## Benchmark: Taily vs TailRemote
Fair same-path comparison (LAN + Tailscale, seeded impairment proxy like upstream):
- End-to-end glass-to-glass latency (p50/p99) at 1080p60 and 1440p60.
- FPS stability under 3% loss + 80 ms RTT; congestion step recovery time.
- Binary size (Linux .so/elf + APK footprint), RSS, CPU% per stream.
- Method: ffmpeg/OBS test pattern source + timestamped frame capture; publish reproducible harness in `bench/`. Compare against upstream's browser-viewer→upstream-Linux-host baseline (their published numbers are Mac; we rerun on Linux for apples-to-apples).

## Suggested changes vs upstream
- Peers declare host+controller caps in one handshake (bidirectional core).
- musl static Linux build; systemd optional.
- Binary postcard protocol for events (upstream uses JSON for control plane).
- Single Rust core across all platforms (upstream: per-OS C).

## QoL features (post-MVP)
- Clipboard sync (bidirectional); paste-to-device text/URL.
- Audio streaming both directions (Android AudioPlaybackCapture / Linux PipeWire).
- TV wake: CEC or `input keyevent WAKEUP`; Wake-on-LAN for Linux peers.
- Multi-device pane: roster via Tailscale API; hot-switch phone/TV.
- Quality modes (`Maxxing` / `Data Saver`); auto bitrate by congestion (str0m CC).
- D-pad↔mouse/scroll mapping on TV; IME keyboard passthrough.
- Screenshot/record button; `taily devices`, `taily watch <peer>` CLI.
- Headless/no-UI mode for servers; runs fine on runit/OpenRC/s6 (no systemd requirement).

## Verification
- `cargo build` (glibc) + `cargo build --target x86_64-unknown-linux-musl` (static).
- `./gradlew assembleDebug` android.
- Bidirectional matrix test: linux↔linux, linux→android, android→linux.
- Acceptance: Linux→mixy D-pad nav ≤50 ms perceived on LAN; benchmark report vs TailRemote.

## Risks
- MediaProjection consent dialog per session on TV — ForegroundService + cached consent; root path later.
- AccessibilityService must be enabled manually on each device — document in setup.
- libei/uinput Wayland input injection varies by compositor — test Hyprland, GNOME, KDE first. X11 path is simpler (XTest) and covers most remaining setups.
- str0m + HEVC packetization: mirror upstream's RTP profile exactly; H.264 fallback mandatory.
- ~~musl: PipeWire/VAAPI link against glibc-oriented libs — musl build may be CLI/headless-only with runtime dlopen of HW libs, or keep glibc for full GUI and musl for headless. Decide at step 5.~~ **Resolved (P4):** `scripts/build-musl.sh` builds statically under podman (Alpine 3.21, no host musl-gcc). `taily-hostd` and `taily-hostless` (no winit, `--no-default-features --features x11`) are static musl binaries; X11 capture stays available via pure-Rust x11rb (no C link; libX11 loaded at runtime). The full GUI `taily` (winit/softbuffer, pure Rust) also compiles under musl; runtime X11/wayland dynamic loading may still require system client libs, so headless musl remains the default artifact. systemd is optional: run scripts for runit/OpenRC/s6 live in `scripts/service/` plus an optional user unit in `packaging/systemd/taily-hostd.service`.
- AGPL-3.0 inheritance + attribution files.

## Assumptions
- Web client phase 2 (str0m WASM works for datachannels; browser video decode path needs work).
- No root for MVP; root/ADB input + CEC wake phase 2.
- "mixy" = device alias for your Android TV box.
