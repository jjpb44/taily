# Taily Benchmark Results (P5)

Measured with `bench/` (`cargo run -p taily-bench --release`), no numbers
hand-edited. Raw JSON:

- `bench/results/taily-loopback.json` — synthetic 1080p30, clean loopback
- `bench/results/taily-loopback-impair.json` — synthetic 1080p30, `tc netem`
  3% loss + 40ms one-way delay (~80ms RTT) on `lo`
- `bench/results/taily-loopback-x11.json` — real X11 capture on `DISPLAY=:1.0`

## Environment

| Item | Value |
| --- | --- |
| CPU | AMD Ryzen 5 5500 (6 cores / 12 threads) |
| Kernel | `7.3.9-1-cachyos-bore-lto` (Linux x86_64) |
| Display | X11 `:1.0`, 1920x1080 |
| Codec | H.264 software, `openh264` 0.9 (`ScreenContentRealTime`, `Complexity::Low`) |
| Transport | `str0m` 0.26 (RustCrypto backend), UDP loopback, 8 Mbps target |
| Build | `--release` |

## 1. Taily own-pipeline loopback (measured)

Synthetic source: 1920x1080, 30 fps target, 90 frames (3 s), 8 Mbps, clean
loopback. Host thread captures/encodes/sends; controller thread depayloads;
decoder thread decodes. All timings in **ms** except where noted.

| Stage | p50 | p95 | p99 | max | mean |
| --- | ---: | ---: | ---: | ---: | ---: |
| capture → encode | 2.256 | 2.633 | 3.332 | 3.332 | 2.303 |
| encode (openh264, 1080p) | 21.156 | 39.921 | 82.626 | 82.626 | 23.356 |
| send → decode arrival (loopback) | 0.149 | 2.809 | 13.525 | 13.525 | 1.056 |
| decode (openh264 + CSC) | 10.718 | 12.138 | 30.124 | 30.124 | 11.173 |
| **end-to-end (glass-to-glass est.)** | **35.370** | **53.168** | **116.379** | **116.379** | **37.903** |

| Metric | Value |
| --- | ---: |
| Frames sent / decoded | 90 / 90 (0.0% loss) |
| Achieved fps / decoded fps | 30.602 / 30.588 |
| Frame interval p50 / p95 / p99 | 33.206 / 42.245 / 80.626 ms |
| CPU (process, host+controller+decoder) | 110.718% |
| RSS final / peak (`VmHWM`) | 56,700 KiB / 101,380 KiB |
| Bytes sent | 507,775 B (keyframes: 2) |
| Strip integrity | 0 corrupt, 0 timestamp mismatches |

Notes: encode p99/max includes the initial IDR keyframe (~75 ms) and the
periodic intra frame (every 60 frames). Steady-state encode is ~19-22 ms.
Synthetic achieved fps slightly exceeds 30 because the 90-frame average
includes startup catch-up after the connection handshake.

### 1b. Impaired loopback (`tc netem`, 3% loss + 80ms RTT)

`sudo -n tc qdisc replace dev lo root netem loss 3% delay 40ms` applied before
the run and removed afterwards (verified `tc qdisc show dev lo` returns to
`noqueue`). 120 frames, synthetic 1080p30.

| Stage | p50 | p95 | p99 | max | mean |
| --- | ---: | ---: | ---: | ---: | ---: |
| capture → encode | 2.290 | 3.092 | 3.722 | 3.798 | 2.359 |
| encode | 21.641 | 32.077 | 66.528 | 76.426 | 23.576 |
| send → decode arrival | 42.125 | 204.910 | 308.127 | 340.102 | 86.323 |
| decode | 11.113 | 14.328 | 21.068 | 30.321 | 11.631 |
| **end-to-end** | **111.106** | **281.807** | **354.676** | **378.109** | **137.083** |

| Metric | Value |
| --- | ---: |
| Frames sent / decoded | 120 / 120 (0.0% frame loss) |
| Achieved fps / decoded fps | 30.408 / 31.458 |
| Frame interval p50 / p99 | 32.918 / 46.388 ms |
| CPU / RSS peak | 111.764% / 101,412 KiB |
| Bytes sent | 660,922 B (keyframes: 2) |

Note: netem drops 3% of **packets**; str0m NACK/RTX recovered all frames, so
frame loss is 0% and tail latency (p99 308 ms) reflects retransmits. The
one-way delay floor is visible in the p50 (~42 ms). Applied to the whole `lo`
device because the benchmark's UDP ports are ephemeral (not a per-port filter).

### 1c. Real X11 capture loopback (measured)

`--source x11`, 1920x1080 real X11 `XShmGetImage`/`GetImage`, 60 frames, clean
loopback. Timestamp strip is overlaid on the captured frame for correlation.

| Stage | p50 | p95 | p99 | max | mean |
| --- | ---: | ---: | ---: | ---: | ---: |
| capture → encode | 11.464 | 15.651 | 18.530 | 18.530 | 12.376 |
| encode | 27.847 | 34.042 | 147.208 | 147.208 | 30.738 |
| send → decode arrival | 0.100 | 0.601 | 1.682 | 1.682 | 0.202 |
| decode | 10.295 | 14.868 | 27.889 | 27.889 | 10.928 |
| **end-to-end** | **50.806** | **56.694** | **176.052** | **176.052** | **54.259** |

| Metric | Value |
| --- | ---: |
| Frames sent / decoded | 60 / 60 (0.0% loss) |
| Achieved fps / decoded fps | 23.323 / 23.327 |
| Frame interval p50 / p99 | 40.826 / 159.804 ms |
| CPU / RSS peak | 118.791% / 108,352 KiB |

X11 capture (`x11rb` `GetImage`/`XShm` -> BGRA conversion) adds ~11-12 ms p50,
plus encode ~28 ms, so each frame exceeds the 33.3 ms 30fps budget on this
CPU: the pipeline is capture+encode limited at ~23 fps in real X11 mode.

## 2. Comparison vs upstream TailRemote

### Upstream published numbers (cited, not apples-to-apples)

Source: `upstream/README.md` and `upstream/tailrtc/README.md` (TailRemote
2.x), plus upstream's published remote-desktop benchmarks:

- <https://tailremote.com/blog/fastest-remote-desktop-benchmark> (9-app
  benchmark at 240 ms RTT)
- <https://tailremote.com/blog/best-remote-desktop-for-mac-benchmark>
- `upstream/tailrtc/README.md` — "Release Benchmark vs. WebRTC M158", measured
  on Apple M3 Pro (`macOS 27.2`, `swift test -c release`), both `TailRTC` and
  Google `libwebrtc M158` driven into the same black-box `libwebrtc` receiver
  through a seeded local UDP impairment proxy:

| Upstream scenario (Apple M3 Pro) | TailRTC (C11) | libwebrtc M158 |
| --- | ---: | ---: |
| 1440p120 HEVC clean LAN, steady p99 | 11.7 ms (120.3 fps, 0 drops) | 87.3 ms (117.5 fps, 20 drops) |
| 4K60 HEVC clean LAN, full p99 | 23.9 ms (60.0 fps, 0 drops) | 151.2 ms (59.6 fps, 11 drops) |
| 1440p60 H.264 3% loss + 80 ms RTT | 38.2–41.0 fps | 4.8 fps |
| 1440p60 step 20→4→15 Mbps, p95 | 121–132 ms | 1,723.4 ms |
| Binary footprint | ~0.49 MB macOS `.dmg` / ~281 KB Arch `.pkg.tar.zst` | ~12.1 MiB `WebRTC.framework` |

### Taily measured vs upstream published (NOT apples-to-apples)

| Dimension | Taily (this repo, measured) | Upstream TailRTC (published) | Caveat |
| --- | --- | --- | --- |
| Machine | AMD Ryzen 5 5500, Linux x86_64 | Apple M3 Pro, macOS 27.2 | Different CPU/OS |
| Codec / encoder | H.264 software `openh264` (CPU) | HEVC/H.264 hardware (VideoToolbox/NVENC/VA-API) | Taily software-encodes; upstream uses HW codecs in benchmark |
| Resolution / fps | 1080p30 target (achieved ~30.6 clean synthetic, ~23 X11) | 1440p120 / 4K60 | Different workload |
| Path measured | Full Taily host→controller loopback: capture + encode + str0m RTP + decode | TailRTC engine vs libwebrtc into a black-box receiver via impairment proxy | Upstream is transport-only; does not include capture/encode/decode |
| End-to-end latency | p50 35.4 ms / p99 116.4 ms clean; p99 354.7 ms @3% loss+80ms RTT | 4K60 full p99 23.9 ms; 1440p120 full p99 33.4 ms | Not comparable codecs/resolutions/machine |
| CPU | 110.7% process (host+controller+decoder threads, 6 cores) | 45.3% (4K60) / 36.4% (1440p120) in TailRTC benchmark | Different process scope |
| Binary size | 6.70 MiB stripped musl static `taily-hostd` (bundled openh264+ring+str0m) | ~281 KB Arch package / 0.47 MiB stripped Linux host | Static vs dynamic; bundled codec vs system libs |

**Conclusion**: Taily's clean 1080p30 software-codec loopback p50 is ~35 ms
end-to-end (dominated by software encode ~21 ms + decode ~11 ms; loopback
transport p50 is 0.15 ms) and holds 30 fps with zero frame loss under 3% packet loss + 80 ms RTT, recovering all frames via str0m
retransmission. Against upstream's published Mac numbers the comparison is
directionally consistent (sub-100 ms glass-to-glass) but **not
apples-to-apples**: different machine, software vs hardware codec, different
resolution/fps, and upstream's published table measures TailRTC transport
rather than a full remote-desktop pipeline. A true same-path benchmark needs
both hosts on the same Linux box plus a shared timestamped Wayland/X11 test
pattern and a common viewer/controller.

### Attempt A — upstream Linux host in podman + headless Wayland (outcome)

**Succeeded at running the upstream host headlessly; no comparable e2e
numbers extracted (time-boxed).**

Reproduced steps:

1. Built upstream Linux host (2.0.0) in a `debian:bookworm-slim` podman
   container (`cmake -G Ninja -DCMAKE_BUILD_TYPE=Release`, with
   `cmake ninja-build gcc libc6-dev pkg-config libwayland-dev
   wayland-protocols libpipewire-0.3-dev libsystemd-dev libssl-dev
   libxkbcommon-dev python3`; `libei-dev` absent in bookworm, optional in
   CMake). Build succeeded; binary 576,952 B unstripped, 493,584 B
   (`0.47 MiB`) stripped.
2. Installed `sway seatd` runtime in the container and started a headless
   Wayland compositor as a non-root user:
   `WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
   sway --unsupported-gpu -c /tmp/sway.conf` → `wayland-1`, output
   `HEADLESS-1` 1280x720.
3. Started upstream host:
   `tailremote up --direct --allow-local --no-serve --port 7442
   --web-dir /work/web` (as non-root, `WAYLAND_DISPLAY=wayland-1`).
4. `GET /t/<token>` returns 302 + `tr_auth` cookie; `GET /api/status` with
   that cookie returned:

```json
{"platform":"linux","screenRecording":true,"accessibility":true,
 "codecs":["H264"],
 "displays":[{"id":"HEADLESS-1","name":"Headless output 1",
              "width":1280,"height":720,"refreshRate":60,"primary":true}]}
```

So the upstream host builds, captures, and serves status/HTTP headlessly under
podman + headless sway. **What was not completed**: upstream's viewer is a
browser PWA, and its captured output was the empty headless sway 1280x720
desktop with no timestamped moving pattern. Extracting comparable
glass-to-glass numbers would require injecting a timestamped Wayland client
into sway and instrumenting the browser viewer (headless Chromium/Playwright
is installed on the host, but wiring this was left beyond the attempted
time-box). The comparison table above therefore uses upstream's published Mac
numbers with the explicit caveat.

Repro script sketch:

```sh
podman run -d --name taily-upstream \
  -v "$PWD:/work:Z" -v /tmp/upstream-build:/out:Z debian:bookworm-slim sleep infinity
podman exec taily-upstream bash -lc \
  'apt-get update && apt-get install -y cmake ninja-build gcc libc6-dev pkg-config \
     libwayland-dev wayland-protocols libpipewire-0.3-dev libsystemd-dev \
     libssl-dev libxkbcommon-dev python3 sway seatd'
# cmake/build upstream/linux into /out/build, then:
podman exec taily-upstream bash -lc \
  'useradd -m tester; mkdir -p /tmp/xdg; chown tester /tmp/xdg; chmod 700 /tmp/xdg;
   su tester -c "XDG_RUNTIME_DIR=/tmp/xdg WLR_BACKENDS=headless WLR_RENDERER=pixman \
     WLR_LIBINPUT_NO_DEVICES=1 sway --unsupported-gpu -c /tmp/sway.conf &";
   sleep 2;
   su tester -c "XDG_RUNTIME_DIR=/tmp/xdg WAYLAND_DISPLAY=wayland-1 \
     /out/build/tailremote up --direct --allow-local --no-serve --port 7442 \
     --web-dir /work/web &"'
```

## 3. Binary / package sizes (measured)

| Artifact | Unstripped | Stripped |
| --- | ---: | ---: |
| Taily musl static `taily-hostd` | 9,134,376 B (8.71 MiB) | 7,024,296 B (6.70 MiB) |
| Taily musl static `taily-hostless` | 8,280,408 B (7.90 MiB) | 6,430,408 B (6.13 MiB) |
| Taily musl static `taily` (GUI) | 13,009,912 B (12.41 MiB) | 9,501,224 B (9.06 MiB) |
| Taily glibc `taily-hostd` | 8,366,168 B (7.98 MiB) | — |
| Taily glibc `taily` | 16,621,088 B (15.85 MiB) | — |
| Android `libtaily_android.so` (arm64 release) | 8,878,072 B (8.47 MiB) | 8,878,072 B (8.47 MiB) |
| Android debug APK `app-debug.apk` | 9,784,700 B (9.33 MiB) | — |
| Upstream Linux host (`tailremote` 2.0.0, podman build) | 576,952 B (0.55 MiB) | 493,584 B (0.47 MiB) |
| Upstream Linux package (published) | ~0.30 MB (Arch `.pkg.tar.zst` / `.deb`) | — |
| Upstream TailRTC minimal (published) | ~325 KB Mbed TLS / ~281 KB Arch package | — |

The Taily Android APK embeds `lib/arm64-v8a/libtaily_android.so` plus
~2.4 MB debug `classes.dex` and Kotlin stdlib; it is a debug build, not a
minified release.

### Why the size delta

- **Bundled software codec**: Taily statically links `openh264` (C encoder +
  decoder) in every binary; upstream dynamically uses system VA-API/NVENC or
  `x264`/OpenH264 via `dlopen` and ships no codec.
- **Bundled, self-contained Rust stack**: `str0m` + `dimpl` + `rcgen` +
  `ring` (RustCrypto/ring TLS+DTLS) + `x11rb` (pure-Rust X11) + Rust std/libc
  are inside the binary. Musl builds are `static-pie`, so libc and all crypto
  are included — no runtime shared-library dependencies.
- **No C `TailRTC`, but still C crypto**: the vendored `str0m-rust-crypto`
  patch keeps ring as the only C crypto dependency (no aws-lc-rs), but ring
  is still compiled and bundled.
- **Upstream is dynamically linked and `-Oz` + LTO**: it links system
  Wayland/PipeWire/OpenSSL and uses `-Os`/`-Oz`, `-flto`, `--gc-sections`,
  stripped release binary — hence ~0.47 MiB binary / ~0.30 MB package.
- **Android**: `.so` is an unstripped 8.47 MiB arm64 Rust cdylib (same
  openh264/str0m/ring payload), and the debug APK adds Kotlin/debug dex.

## 4. Reproduce

```sh
cargo run -p taily-bench --release
cargo run -p taily-bench --release -- --impair --frames 120 \
  --out bench/results/taily-loopback-impair.json
cargo run -p taily-bench --release -- --source x11 --frames 60 \
  --out bench/results/taily-loopback-x11.json
cargo test --workspace
```

All sizes above were measured with `stat -c%s`; strip measurements with
`strip --strip-all` on copies. Upstream build size from the podman build in
Attempt A. No metric was fabricated; N/A items are stated as not measured.

## 5. Post-F2 — decoder factory + latency tuning

Raw JSON (same harness, `--release`, same Ryzen 5 5500):

- `bench/results/taily-loopback-postf2.json` — synthetic 1080p30, clean, 90 frames
- `bench/results/taily-loopback-impair-postf2.json` — synthetic 1080p30,
  `tc netem` 3% loss + 40 ms one-way delay, 120 frames

### What changed

- **Decoder path**: `watch` and `taily-bench` now build decoders through
  `DecoderFactory::best(codec)`; H.264 tries VA-API then falls back to
  `OpenH264Decoder`. HEVC requires VA-API (openh264 cannot decode H.265).
- **VA-API implementation**: chosen fallback `ffmpeg-next` 9.1 (system
  libavcodec) behind the `vaapi` feature, using true VA-API hwaccel
  (`AV_HWDEVICE_TYPE_VAAPI` → surface → `av_hwframe_transfer_data` NV12 →
  `nv12_to_bgra`). Direct libva bindings were rejected because `libva-sys`
  is not vendored and hand-writing H.264 + HEVC SPS/PPS/slice parsers plus
  VA buffer plumbing exceeds the >300-line threshold; `vainfo` is also not
  installed on this host.
- **GPU reality check**: `vainfo` is absent and this box has an NVIDIA
  GTX 1660 SUPER with the proprietary driver and **no**
  `/usr/lib/dri/nvidia_drv_video.so`; `libva` 1.24 fails with
  `Trying to open /usr/lib/dri/nvidia_drv_video.so` → `va_openDriver() returns -1`.
  `av_hwdevice_ctx_create(VAAPI)` fails the same way, so `DecoderFactory::best`
  correctly falls back to software openh264 on this machine. VA-API decode
  numbers therefore remain software numbers; the real VA-API smoke tests are
  `#[ignore]`d (`cargo test -p taily-linux --features vaapi -- --ignored`)
  and fail here with `av_hwdevice_ctx_create failed` as expected.
- **Latency tuning**: `openh264` 0.9.10 (`openh264-sys2` 2.7.0 bindings)
  exposes no intra-refresh fields (`bEnableIntraRefresh` /
  `uiIntraRefreshInterval` are absent from `SEncParamExt`), so intra refresh
  could not be enabled. Periodic IDR was lengthened from 2 s to 6 s
  (`fps * 6`), keeping keyframe-on-new-session and relying on PLI-driven
  `force_key` for recovery. This removes the periodic ~75 ms IDR from the
  90/120-frame runs (keyframes 2 → 1) and lowers encode p95/p99 tails.

### Clean loopback: before vs after

| Stage (ms) | before p50 | after p50 | before p95 | after p95 | before p99 | after p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| capture → encode | 2.256 | 2.322 | 2.633 | 3.209 | 3.332 | 3.715 |
| encode | 21.156 | 21.357 | 39.921 | 23.868 | 82.626 | 74.679 |
| send → decode arrival | 0.149 | 0.193 | 2.809 | 2.070 | 13.525 | 2.881 |
| decode | 10.718 | 10.893 | 12.138 | 12.668 | 30.124 | 29.330 |
| **end-to-end** | **35.370** | **35.754** | **53.168** | **41.892** | **116.379** | **107.214** |

| Metric | before | after |
| --- | ---: | ---: |
| Frames sent / decoded | 90 / 90 | 90 / 90 |
| Keyframes | 2 | 1 |
| Bytes sent | 507,775 | 480,035 |
| Achieved fps | 30.602 | 30.509 |
| CPU % | 110.718 | 107.937 |
| RSS peak KiB | 101,380 | 100,952 |

### Impaired loopback (3% loss + 80 ms RTT): before vs after

| Stage (ms) | before p50 | after p50 | before p95 | after p95 | before p99 | after p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| capture → encode | 2.290 | 2.305 | 3.092 | 2.850 | 3.722 | 3.509 |
| encode | 21.641 | 21.232 | 32.077 | 25.820 | 66.528 | 42.572 |
| send → decode arrival | 42.125 | 41.991 | 204.910 | 202.430 | 308.127 | 274.797 |
| decode | 11.113 | 10.998 | 14.328 | 12.168 | 21.068 | 13.182 |
| **end-to-end** | **111.106** | **103.500** | **281.807** | **260.192** | **354.676** | **327.679** |

| Metric | before | after |
| --- | ---: | ---: |
| Frames sent / decoded | 120 / 120 | 120 / 120 |
| Keyframes | 2 | 1 |
| Bytes sent | 660,922 | 622,483 |
| Achieved fps | 30.408 | 30.413 |
| CPU % | 111.764 | 106.759 |
| RSS peak KiB | 101,412 | 101,160 |

**Honest read**: end-to-end p50 is unchanged (~35.8 ms clean) because software
openh264 encode (~21 ms) + decode (~11 ms) still dominate; the tuning cuts the
encode/end-to-end **tail** (p95 53.2 → 41.9 ms clean, p99 116.4 → 107.2 ms;
impaired p50 111.1 → 103.5 ms, p99 354.7 → 327.7 ms) by removing the periodic
IDR. Hitting an e2e p50 < 15 ms target requires the VA-API hardware decode
(and hardware encode) on a machine with a working VA-API driver; not possible
to measure on this NVIDIA/no-`nvidia-vaapi-driver` host.
