# Taily benchmark harness (`taily-bench`)

Reproducible end-to-end loopback benchmark for Taily's own pipeline:
`capture -> openh264 encode -> str0m RTP (UDP loopback) -> openh264 decode`.

## Run

```sh
cargo run -p taily-bench --release
```

Default output: `bench/results/taily-loopback.json` plus a human summary on
stdout. Common options:

```sh
# Synthetic 1920x1080 test pattern, 30fps target, 90 frames (default)
cargo run -p taily-bench --release

# Real X11 capture (requires DISPLAY)
cargo run -p taily-bench --release -- --source x11 --frames 60 \
  --out bench/results/taily-loopback-x11.json

# Impaired: tc netem 3% loss + 40ms delay on lo (~80ms RTT), auto-restored
cargo run -p taily-bench --release -- --impair --frames 120 \
  --out bench/results/taily-loopback-impair.json

# Per-frame trace to stderr (diagnostics)
TAILY_BENCH_TRACE=1 cargo run -p taily-bench --release -- --frames 12
```

Full option list: `cargo run -p taily-bench --release -- --help`.

## What is measured

- **Source**: synthetic 1080p frame generator (moving bar/line + gradient) at
  `--fps`, or real X11 capture. No X11 dependency in synthetic mode.
- **Timestamp strip**: two rows of 64 black/white blocks in the top-left of
  each frame encode `(frame_index, wallclock_us_at_capture_start)`. The
  decoded BGRA frame is read back to recover the timestamp (same monotonic
  clock), giving a glass-to-glass estimate. A unit test verifies the
  round-trip.
- **Stages** (all in ms, percentiles p50/p95/p99/max/mean):
  - `capture_to_encode`: capture-start timestamp -> encode start
  - `encode`: `OpenH264Encoder::encode_frame`
  - `send_to_decode_arrival`: host `write_video` call -> controller
    `on_media_data` callback (includes RTP packetize, crypto, UDP, str0m
    depayload/pacing)
  - `decode`: `DecoderFactory::best(H264)` (`VaapiDecoder` if built with
  `--features vaapi` and a VA-API driver works, otherwise `OpenH264Decoder`)
  + I420/NV12->BGRA conversion
  - `end_to_end`: decoded-frame-ready wallclock minus embedded capture-start
    timestamp
- **fps stability**: host send-time frame intervals (p50/p95/p99) and
  achieved/decoded fps.
- **CPU%**: `/proc/self/stat` utime+stime delta over the streaming window
  (first send -> end of decode), divided by elapsed. The process includes
  host + controller + decoder threads, so it can exceed 100% on multi-core.
- **RSS**: `/proc/self/status` `VmRSS` sampled during the run and `VmHWM`
  peak.
- **Impairment**: `--impair` applies
  `sudo -n tc qdisc replace dev lo root netem loss 3% delay 40ms` and always
  removes it in a `Drop` guard (`tc qdisc del dev lo root`). If `sudo -n`
  fails, the run proceeds unimpaired and the JSON records `impaired: false`.

## Notes

- The host and controller run in one process (host thread, controller poll
  thread, decoder thread) over real UDP loopback and real str0m/dimpl wire
  cryptography.
- Software openh264 at 1080p is the encode bottleneck on the dev machine
  (~21-33 ms p50), so the 30fps target is roughly encode-limited.
- Results and methodology: `bench/RESULTS.md`.
