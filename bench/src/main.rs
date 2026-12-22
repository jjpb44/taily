//! `taily-bench`: reproducible end-to-end loopback benchmark for Taily.
//!
//! Runs a real host controller pair in one process through the production
//! capture -> openh264 encode -> str0m RTP -> openh264 decode path.
//!
//! - Source: synthetic 1080p30 test pattern (moving bar, timestamp strip) or
//!   real X11 capture (`--source x11`).
//! - Timestamp strip: two rows of 16x16 black/white blocks in the top-left
//!   encoding `(frame_index, wallclock_us_at_capture_start)`. Decoded frames
//!   read the strip back, yielding a glass-to-glass estimate on the same
//!   monotonic clock.
//! - Impairment: `--impair` applies `tc netem loss 3% delay 40ms` (80 ms RTT)
//!   on `lo` via `sudo -n` and always restores the qdisc on drop.
//! - Output: JSON (`--out`, default `bench/results/taily-loopback.json`) and a
//!   human summary on stdout.
//!
//! Run: `cargo run -p taily-bench --release`

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use str0m::media::MediaTime;

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::session::{Host, MediaSample, TailySession, INPUT_CHANNEL};
use taily_core::signaling::InProcessSignaling;
use taily_linux::controller::decode::{Decoder, OpenH264Decoder};
use taily_linux::frame::Frame;
use taily_linux::host::capture::{FrameSource, X11Capture};
use taily_linux::host::encode::{Encoder, OpenH264Encoder};

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum SourceKind {
    Synthetic { width: u32, height: u32 },
    X11,
}

struct Args {
    source: SourceKind,
    frames: u64,
    fps: u32,
    bitrate_kbps: u32,
    out: PathBuf,
    impair: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut source = SourceKind::Synthetic {
        width: 1920,
        height: 1080,
    };
    let mut frames = 90u64;
    let mut fps = 30u32;
    let mut bitrate_kbps = 8000u32;
    let mut out: Option<PathBuf> = None;
    let mut impair = false;

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        let mut next = |what: &str| -> Result<String, String> {
            i += 1;
            argv.get(i)
                .cloned()
                .ok_or_else(|| format!("{what} needs a value"))
        };
        match a {
            "--source" => {
                let v = next("--source")?;
                source = match v.as_str() {
                    "synthetic" => match source {
                        SourceKind::Synthetic { width, height } => {
                            SourceKind::Synthetic { width, height }
                        }
                        SourceKind::X11 => SourceKind::Synthetic {
                            width: 1920,
                            height: 1080,
                        },
                    },
                    "x11" => SourceKind::X11,
                    other => return Err(format!("unknown --source `{other}` (synthetic|x11)")),
                };
            }
            "--width" => {
                let v = next("--width")?;
                let w: u32 = v.parse().map_err(|_| format!("bad --width `{v}`"))?;
                source = match source {
                    SourceKind::Synthetic { height, .. } => SourceKind::Synthetic { width: w, height },
                    SourceKind::X11 => SourceKind::Synthetic { width: w, height: 1080 },
                };
            }
            "--height" => {
                let v = next("--height")?;
                let h: u32 = v.parse().map_err(|_| format!("bad --height `{v}`"))?;
                source = match source {
                    SourceKind::Synthetic { width, .. } => SourceKind::Synthetic { width, height: h },
                    SourceKind::X11 => SourceKind::Synthetic { width: 1920, height: h },
                };
            }
            "--frames" => {
                let v = next("--frames")?;
                frames = v.parse().map_err(|_| format!("bad --frames `{v}`"))?;
                if frames == 0 {
                    return Err("--frames must be >= 1".into());
                }
            }
            "--fps" => {
                let v = next("--fps")?;
                fps = v.parse().map_err(|_| format!("bad --fps `{v}`"))?;
                if fps == 0 {
                    return Err("--fps must be >= 1".into());
                }
            }
            "--bitrate-kbps" => {
                let v = next("--bitrate-kbps")?;
                bitrate_kbps = v.parse().map_err(|_| format!("bad --bitrate-kbps `{v}`"))?;
            }
            "--out" => {
                out = Some(PathBuf::from(next("--out")?));
            }
            "--impair" => impair = true,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument `{other}` (try --help)")),
        }
        i += 1;
    }

    let out = out.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("results")
            .join("taily-loopback.json")
    });

    Ok(Args {
        source,
        frames,
        fps,
        bitrate_kbps,
        out,
        impair,
    })
}

fn print_help() {
    println!(
        "usage: taily-bench [options]\n\
         \n\
         --source synthetic|x11   frame source (default synthetic)\n\
         --width N --height N     synthetic dimensions (default 1920x1080)\n\
         --fps N                  target frame rate (default 30)\n\
         --frames N               frames to send (default 90)\n\
         --bitrate-kbps N         openh264 target bitrate (default 8000)\n\
         --out PATH               JSON output path (default bench/results/taily-loopback.json)\n\
         --impair                 apply tc netem 3% loss + 40ms delay on lo (80ms RTT), auto-restore\n\
         -h, --help               show this help"
    );
}

// ---------------------------------------------------------------------------
// Timestamp strip
// ---------------------------------------------------------------------------

/// Two rows of 64 black/white blocks in the top-left corner of a frame.
/// Block size scales down for small test frames.
#[derive(Clone, Copy, Debug)]
struct Strip {
    block: u32,
}

impl Strip {
    fn new(width: u32, height: u32) -> Self {
        let mut b = (width / 64).clamp(1, 16);
        if height / 2 < b {
            b = (height / 2).max(1);
        }
        Self { block: b }
    }

    fn stamp(&self, frame: &mut Frame, slot: u32, value: u64) {
        let b = self.block;
        let y0 = slot * b;
        let stride = frame.stride as usize;
        for bit in 0..64u32 {
            let one = (value >> (63 - bit)) & 1 == 1;
            let px: [u8; 4] = if one {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 255]
            };
            let x0 = bit * b;
            for y in y0..y0 + b {
                for x in x0..x0 + b {
                    let o = y as usize * stride + x as usize * 4;
                    if o + 4 <= frame.bgra.len() {
                        frame.bgra[o..o + 4].copy_from_slice(&px);
                    }
                }
            }
        }
    }

    fn read(&self, frame: &Frame, slot: u32) -> u64 {
        let b = self.block;
        let y0 = slot * b;
        let stride = frame.stride as usize;
        let mut out = 0u64;
        for bit in 0..64u32 {
            let cx = bit * b + b / 2;
            let cy = y0 + b / 2;
            let o = cy as usize * stride + cx as usize * 4;
            let (lum, _) = if o + 4 <= frame.bgra.len() {
                let p = &frame.bgra[o..o + 4];
                ((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3, true)
            } else {
                (0, false)
            };
            out = (out << 1) | u64::from(lum >= 128);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Frame sources
// ---------------------------------------------------------------------------

enum Source {
    Synthetic {
        width: u32,
        height: u32,
        strip: Strip,
    },
    X11 {
        cap: X11Capture,
        strip: Strip,
    },
}

impl Source {
    fn new(kind: SourceKind) -> Result<Self, String> {
        match kind {
            SourceKind::Synthetic { width, height } => Ok(Self::Synthetic {
                width,
                height,
                strip: Strip::new(width, height),
            }),
            SourceKind::X11 => {
                let cap = X11Capture::new().map_err(|e| format!("x11 capture: {e}"))?;
                let (w, h) = cap.dimensions();
                Ok(Self::X11 {
                    cap,
                    strip: Strip::new(w, h),
                })
            }
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        match self {
            Source::Synthetic { width, height, .. } => (*width, *height),
            Source::X11 { cap, .. } => cap.dimensions(),
        }
    }

    /// Produce one frame and stamp `(frame_idx, t_src_us)` into its strip.
    fn capture(&mut self, frame_idx: u64, t_src_us: u64) -> Result<Frame, String> {
        let mut frame = match self {
            Source::Synthetic { width, height, .. } => synthetic_frame(*width, *height, frame_idx),
            Source::X11 { cap, .. } => cap.capture().map_err(|e| format!("x11 capture: {e}"))?,
        };
        let strip = match self {
            Source::Synthetic { strip, .. } | Source::X11 { strip, .. } => *strip,
        };
        strip.stamp(&mut frame, 0, frame_idx);
        strip.stamp(&mut frame, 1, t_src_us);
        Ok(frame)
    }
}

fn synthetic_frame(width: u32, height: u32, frame_idx: u64) -> Frame {
    let w = width as usize;
    let h = height as usize;
    let mut bgra = vec![0u8; w * h * 4];

    // Background: slow vertical luminance gradient.
    for y in 0..h {
        let base = 16 + (y * 48 / h.max(1)) as u8;
        let row = &mut bgra[y * w * 4..(y + 1) * w * 4];
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let ripple = ((x + y * 3 + frame_idx as usize) % 64) as u8;
            px[0] = base;
            px[1] = base.saturating_add(ripple / 4);
            px[2] = base.saturating_add(24);
            px[3] = 255;
        }
    }

    // Moving vertical bar.
    let bar_x = ((frame_idx as usize * 37) % w.max(1)) as usize;
    let bar_w = (w / 24).max(8);
    for y in 0..h {
        for x in bar_x..(bar_x + bar_w).min(w) {
            let o = y * w * 4 + x * 4;
            bgra[o] = 40;
            bgra[o + 1] = 200;
            bgra[o + 2] = 255;
            bgra[o + 3] = 255;
        }
    }

    // Moving horizontal line.
    let line_y = ((frame_idx as usize * 11) % h.max(1)) as usize;
    for y in line_y..(line_y + 6).min(h) {
        for x in 0..w {
            let o = y * w * 4 + x * 4;
            bgra[o] = 255;
            bgra[o + 1] = 255;
            bgra[o + 2] = 240;
            bgra[o + 3] = 255;
        }
    }

    Frame {
        bgra,
        width,
        height,
        stride: width * 4,
        keyframe_hint: false,
    }
}

// ---------------------------------------------------------------------------
// Impairment (tc netem on lo)
// ---------------------------------------------------------------------------

struct ImpairGuard {
    applied: bool,
}

impl ImpairGuard {
    fn apply(enabled: bool) -> Self {
        if !enabled {
            return Self { applied: false };
        }
        let sudo_ok = Command::new("sudo")
            .args(["-n", "true"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !sudo_ok {
            eprintln!("impair: SKIP (sudo -n unavailable)");
            return Self { applied: false };
        }
        let st = Command::new("sudo")
            .args([
                "-n",
                "tc",
                "qdisc",
                "replace",
                "dev",
                "lo",
                "root",
                "netem",
                "loss",
                "3%",
                "delay",
                "40ms",
            ])
            .status();
        match st {
            Ok(s) if s.success() => {
                eprintln!("impair: applied tc netem loss 3% delay 40ms on lo (≈80ms RTT)");
                Self { applied: true }
            }
            _ => {
                eprintln!("impair: SKIP (tc netem apply failed)");
                Self { applied: false }
            }
        }
    }
}

impl Drop for ImpairGuard {
    fn drop(&mut self) {
        if !self.applied {
            return;
        }
        let st = Command::new("sudo")
            .args(["-n", "tc", "qdisc", "del", "dev", "lo", "root"])
            .status();
        match st {
            Ok(s) if s.success() => eprintln!("impair: restored (tc qdisc del dev lo root)"),
            _ => eprintln!("impair: WARNING failed to restore lo qdisc"),
        }
    }
}

// ---------------------------------------------------------------------------
// /proc metrics
// ---------------------------------------------------------------------------

fn proc_cpu_ticks() -> Option<u64> {
    let s = fs::read_to_string("/proc/self/stat").ok()?;
    let close = s.rfind(')')?;
    let fields: Vec<&str> = s[close + 1..].split_whitespace().collect();
    // field 3 is state at index 0; utime is field 14 -> index 11, stime 15 -> 12.
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some(utime + stime)
}

fn proc_status_kb(key: &str) -> Option<u64> {
    let s = fs::read_to_string("/proc/self/status").ok()?;
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let num = rest
                .trim_start_matches(|c: char| c == ':' || c.is_whitespace())
                .split_whitespace()
                .next()?;
            return num.parse::<u64>().ok();
        }
    }
    None
}

fn clock_tck() -> f64 {
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 {
        v as f64
    } else {
        100.0
    }
}

// ---------------------------------------------------------------------------
// Session metadata
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct HostMeta {
    t_src_us: u64,
    encode_start_us: u64,
    encode_us: u64,
    send_us: u64,
}

struct StreamWindow {
    start_us: AtomicU64,
    start_ticks: AtomicU64,
}

impl StreamWindow {
    fn new() -> Self {
        Self {
            start_us: AtomicU64::new(0),
            start_ticks: AtomicU64::new(0),
        }
    }
}

struct HostResult {
    frames_sent: u64,
    bytes_sent: u64,
    keyframes: u64,
    width: u32,
    height: u32,
    send_times_us: Vec<u64>,
    capture_us: Vec<u64>,
    encode_us: Vec<u64>,
    send_dur_us: Vec<u64>,
    error: Option<String>,
}

fn host_caps(fps: u32, bitrate_kbps: u32) -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: fps.min(u16::MAX as u32) as u16,
        max_bitrate_mbps: (bitrate_kbps / 1000).max(1).min(u16::MAX as u32) as u16,
        display_id: 0,
        local_hosts: true,
        local_controls: false,
    }
}

fn controller_caps(fps: u32, bitrate_kbps: u32) -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: fps.min(u16::MAX as u32) as u16,
        max_bitrate_mbps: (bitrate_kbps / 1000).max(1).min(u16::MAX as u32) as u16,
        display_id: 0,
        local_hosts: false,
        local_controls: true,
    }
}

fn pump_host(host: &mut Host, max_wait: Duration) {
    let _ = host.handle_events();
    let now = Instant::now();
    let wait = host
        .poll_timeout()
        .saturating_duration_since(now)
        .clamp(Duration::from_millis(1), max_wait.max(Duration::from_millis(1)));
    let _ = host.poll_udp(wait);
}

// ---------------------------------------------------------------------------
// Host thread
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run_host(
    host_sig: InProcessSignaling,
    source_kind: SourceKind,
    args_frames: u64,
    args_fps: u32,
    args_bitrate_kbps: u32,
    bench_start: Instant,
    meta_map: Arc<Mutex<HashMap<u64, HostMeta>>>,
    window: Arc<StreamWindow>,
    host_sent_all: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> HostResult {
    let mut res = HostResult {
        frames_sent: 0,
        bytes_sent: 0,
        keyframes: 0,
        width: 0,
        height: 0,
        send_times_us: Vec::new(),
        capture_us: Vec::new(),
        encode_us: Vec::new(),
        send_dur_us: Vec::new(),
        error: None,
    };

    let offer = match host_sig.recv() {
        Ok(o) => o,
        Err(e) => {
            res.error = Some(format!("host recv offer: {e}"));
            return res;
        }
    };
    let caps = host_caps(args_fps, args_bitrate_kbps);
    let (mut host, answer) = match TailySession::accept_as_host(&caps, &offer) {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(format!("accept_as_host: {e}"));
            let _ = host_sig.send("");
            return res;
        }
    };
    if let Err(e) = host_sig.send(&answer) {
        res.error = Some(format!("host send answer: {e}"));
        return res;
    }

    // Open the source and encoder.
    let mut source = match Source::new(source_kind) {
        Ok(s) => s,
        Err(e) => {
            res.error = Some(e);
            return res;
        }
    };
    let (width, height) = source.dimensions();
    res.width = width;
    res.height = height;
    let mut encoder = match OpenH264Encoder::new(
        width,
        height,
        args_fps,
        args_bitrate_kbps.saturating_mul(1000),
    ) {
        Ok(e) => e,
        Err(e) => {
            res.error = Some(format!("encoder init: {e}"));
            return res;
        }
    };

    // Wait for ICE + data channel.
    let conn_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if host.is_connected() && host.channel_open(INPUT_CHANNEL) {
            break;
        }
        if Instant::now() >= conn_deadline {
            res.error = Some(format!(
                "host connection timeout (connected={}, input_channel={})",
                host.is_connected(),
                host.channel_open(INPUT_CHANNEL)
            ));
            return res;
        }
        pump_host(&mut host, Duration::from_millis(5));
    }

    let fps = args_fps.max(1);
    let period = Duration::from_secs_f64(1.0 / fps as f64);
    let rtp_step = ((90_000u32 / fps).max(1)) as u64;
    let mut rtp_ts: u64 = 0;
    let pace_start = Instant::now();
    let mut window_set = false;

    for idx in 0..args_frames {
        // Pace against the nominal start time (no catch-up burst).
        let target = pace_start + period * (idx as u32);
        let mut pumped = false;
        loop {
            let now = Instant::now();
            if now >= target {
                // Even when the encoder is slower than real time, drive str0m's
                // pacer/timers so queued RTP is actually transmitted.
                if !pumped {
                    pump_host(&mut host, Duration::from_millis(1));
                }
                break;
            }
            let rem = (target - now).min(Duration::from_millis(5));
            pump_host(&mut host, rem);
            pumped = true;
        }

        let t_src_us = bench_start.elapsed().as_micros() as u64;
        let frame = match source.capture(idx, t_src_us) {
            Ok(f) => f,
            Err(e) => {
                res.error = Some(format!("capture {idx}: {e}"));
                break;
            }
        };
        let encode_start_us = bench_start.elapsed().as_micros() as u64;
        let chunks = match encoder.encode_frame(&frame, idx == 0) {
            Ok(c) => c,
            Err(e) => {
                res.error = Some(format!("encode {idx}: {e}"));
                break;
            }
        };
        let encode_end_us = bench_start.elapsed().as_micros() as u64;

        for chunk in chunks {
            let send_us = bench_start.elapsed().as_micros() as u64;
            let bytes = chunk.data.len() as u64;
            {
                let mut map = meta_map.lock().unwrap();
                map.insert(
                    idx,
                    HostMeta {
                        t_src_us,
                        encode_start_us,
                        encode_us: encode_end_us.saturating_sub(encode_start_us),
                        send_us,
                    },
                );
            }
            if !window_set {
                window.start_us.store(send_us, Ordering::SeqCst);
                if let Some(ticks) = proc_cpu_ticks() {
                    window.start_ticks.store(ticks, Ordering::SeqCst);
                }
                window_set = true;
            }
            let mt = MediaTime::from_90khz(rtp_ts);
            if let Err(e) = host.write_video(Instant::now(), mt, chunk.data) {
                res.error = Some(format!("write_video {idx}: {e}"));
                break;
            }
            let now_us = bench_start.elapsed().as_micros() as u64;
            let send_dur = now_us.saturating_sub(send_us);
            rtp_ts = rtp_ts.wrapping_add(rtp_step);

            res.frames_sent += 1;
            res.bytes_sent += bytes;
            if chunk.is_keyframe {
                res.keyframes += 1;
            }
            res.send_times_us.push(send_us);
            res.capture_us.push(encode_start_us.saturating_sub(t_src_us));
            res.encode_us.push(encode_end_us.saturating_sub(encode_start_us));
            res.send_dur_us.push(send_dur);
        }
    }

    host_sent_all.store(true, Ordering::SeqCst);

    // Keep the host session alive (RTCP, retransmits, keyframe reqs) until the
    // controller finishes decoding or the guard deadline elapses.
    let guard_deadline = Instant::now() + Duration::from_secs(120);
    while !stop.load(Ordering::SeqCst) && Instant::now() < guard_deadline {
        pump_host(&mut host, Duration::from_millis(5));
    }
    res
}

// ---------------------------------------------------------------------------
// Statistics helpers
// ---------------------------------------------------------------------------

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn pct_of(sorted_ms: &[f64], p: f64) -> f64 {
    let n = sorted_ms.len();
    let idx = ((p / 100.0) * n as f64).ceil() as usize;
    sorted_ms[idx.saturating_sub(1).min(n - 1)]
}

fn ms_stats(vals_us: &[u64]) -> Value {
    if vals_us.is_empty() {
        return json!({"n": 0, "p50": null, "p95": null, "p99": null, "mean": null, "max": null});
    }
    let mut ms: Vec<f64> = vals_us.iter().map(|v| *v as f64 / 1000.0).collect();
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    json!({
        "n": ms.len(),
        "p50": round3(pct_of(&ms, 50.0)),
        "p95": round3(pct_of(&ms, 95.0)),
        "p99": round3(pct_of(&ms, 99.0)),
        "mean": round3(mean),
        "max": round3(*ms.last().unwrap()),
    })
}

fn timestamp_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Format as `<unix_seconds>`; avoids a chrono dependency.
    format!("unix:{secs}")
}

// ---------------------------------------------------------------------------
// Decoded frame stats
// ---------------------------------------------------------------------------

struct DecodedStat {
    arrival_us: u64,
    decode_us: u64,
    meta: HostMeta,
    e2e_us: u64,
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn run(args: Args) -> Result<Value, String> {
    let _impair = ImpairGuard::apply(args.impair);
    let impaired_applied = _impair.applied;

    let bench_start = Instant::now();
    let meta_map: Arc<Mutex<HashMap<u64, HostMeta>>> = Arc::new(Mutex::new(HashMap::new()));
    let window = Arc::new(StreamWindow::new());
    let host_sent_all = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));

    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();

    let meta_map_h = meta_map.clone();
    let window_h = window.clone();
    let sent_h = host_sent_all.clone();
    let stop_h = stop.clone();
    let frames = args.frames;
    let fps = args.fps;
    let bitrate = args.bitrate_kbps;
    let source_kind = args.source;

    let host_handle = thread::spawn(move || {
        run_host(
            host_sig,
            source_kind,
            frames,
            fps,
            bitrate,
            bench_start,
            meta_map_h,
            window_h,
            sent_h,
            stop_h,
        )
    });

    let ccaps = controller_caps(args.fps, args.bitrate_kbps);
    let mut ctrl = TailySession::connect_as_controller(&ccaps, &mut ctrl_sig)
        .map_err(|e| format!("controller connect: {e}"))?;

    let (dec_tx, dec_rx) = mpsc::channel::<(u64, MediaSample)>();
    ctrl.on_media_data(move |sample| {
        let arrival_us = bench_start.elapsed().as_micros() as u64;
        let _ = dec_tx.send((arrival_us, sample));
    });

    let mut decoder = OpenH264Decoder::new().map_err(|e| format!("h264 decoder: {e}"))?;
    let decoded_count = Arc::new(AtomicU64::new(0));
    let decoder_quit = Arc::new(AtomicBool::new(false));
    let dc_h = decoded_count.clone();
    let quit_h = decoder_quit.clone();
    let meta_map_d = meta_map.clone();
    let decoder_handle = thread::spawn(move || -> (Vec<DecodedStat>, u64, u64, u64) {
        use std::sync::mpsc::RecvTimeoutError;
        let mut decoded: Vec<DecodedStat> = Vec::new();
        let mut samples_received = 0u64;
        let mut corrupt_strip = 0u64;
        let mut strip_mismatch = 0u64;

        let mut process = |arrival_us: u64, sample: MediaSample| {
            samples_received += 1;
            let dec_start = bench_start.elapsed().as_micros() as u64;
            let out = decoder.decode(&sample.data, sample.keyframe);
            let dec_end = bench_start.elapsed().as_micros() as u64;
            if let Some(frame) = out.last() {
                let rst = Strip::new(frame.width, frame.height);
                let idx = rst.read(frame, 0);
                let strip_ts = rst.read(frame, 1);
                let meta = meta_map_d.lock().unwrap().get(&idx).cloned();
                match meta {
                    Some(meta) => {
                        if strip_ts != meta.t_src_us {
                            strip_mismatch += 1;
                        }
                        let e2e_us = dec_end.saturating_sub(meta.t_src_us);
                        if std::env::var_os("TAILY_BENCH_TRACE").is_some() {
                            eprintln!(
                                "trace idx={idx} cap={}us enc={}us send={}us arr={}us dec={}us e2e={}us",
                                meta.encode_start_us.saturating_sub(meta.t_src_us),
                                meta.encode_us,
                                meta.send_us,
                                arrival_us.saturating_sub(meta.send_us),
                                dec_end.saturating_sub(dec_start),
                                e2e_us
                            );
                        }
                        decoded.push(DecodedStat {
                            arrival_us,
                            decode_us: dec_end.saturating_sub(dec_start),
                            meta,
                            e2e_us,
                        });
                        dc_h.store(decoded.len() as u64, Ordering::SeqCst);
                    }
                    None => corrupt_strip += 1,
                }
            }
        };

        loop {
            match dec_rx.recv_timeout(Duration::from_millis(20)) {
                Ok((arrival_us, sample)) => process(arrival_us, sample),
                Err(RecvTimeoutError::Timeout) => {
                    if quit_h.load(Ordering::SeqCst) {
                        while let Ok((arrival_us, sample)) = dec_rx.try_recv() {
                            process(arrival_us, sample);
                        }
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        (decoded, samples_received, corrupt_strip, strip_mismatch)
    });

    let nominal = Duration::from_secs_f64(frames as f64 / args.fps.max(1) as f64);
    let total_deadline = Instant::now() + Duration::from_secs(30) + nominal * 3;
    let mut max_rss_kb: u64 = 0;
    let mut seen_decoded: u64 = 0;
    let mut progress_at = Instant::now();
    let mut last_rss_poll = Instant::now() - Duration::from_millis(100);

    loop {
        let dc = decoded_count.load(Ordering::SeqCst);
        if dc != seen_decoded {
            seen_decoded = dc;
            progress_at = Instant::now();
        }
        if dc >= frames {
            break;
        }
        if host_sent_all.load(Ordering::SeqCst)
            && progress_at.elapsed() >= Duration::from_millis(1500)
        {
            break;
        }
        if Instant::now() >= total_deadline {
            break;
        }

        if last_rss_poll.elapsed() >= Duration::from_millis(50) {
            if let Some(kb) = proc_status_kb("VmRSS:") {
                max_rss_kb = max_rss_kb.max(kb);
            }
            last_rss_poll = Instant::now();
        }

        if let Err(e) = ctrl.handle_events() {
            eprintln!("controller handle_events: {e}");
        }
        let now = Instant::now();
        let wait = ctrl
            .poll_timeout()
            .saturating_duration_since(now)
            .clamp(Duration::from_millis(1), Duration::from_millis(3));
        if let Err(e) = ctrl.poll_udp(wait) {
            eprintln!("controller poll_udp: {e}");
        }
    }

    decoder_quit.store(true, Ordering::SeqCst);
    let (decoded, samples_received, corrupt_strip, strip_mismatch) = decoder_handle
        .join()
        .map_err(|_| "decoder thread panicked".to_string())?;
    stop.store(true, Ordering::SeqCst);
    let host_res = host_handle
        .join()
        .map_err(|_| "host thread panicked".to_string())?;
    if let Some(err) = &host_res.error {
        eprintln!("host error: {err}");
    }

    // End-of-run process metrics.
    let end_us = bench_start.elapsed().as_micros() as u64;
    let final_rss_kb = proc_status_kb("VmRSS:").unwrap_or(max_rss_kb);
    let sampled_peak_kb = max_rss_kb.max(final_rss_kb);
    let hwm_kb = proc_status_kb("VmHWM:").unwrap_or(sampled_peak_kb).max(sampled_peak_kb);
    let end_ticks = proc_cpu_ticks();

    // Latency vectors (microseconds).
    let mut capture_to_encode_us = Vec::new();
    let mut encode_us_v = Vec::new();
    let mut send_to_arrival_us = Vec::new();
    let mut decode_us_v = Vec::new();
    let mut e2e_us_v = Vec::new();
    for d in &decoded {
        let m = &d.meta;
        capture_to_encode_us.push(m.encode_start_us.saturating_sub(m.t_src_us));
        encode_us_v.push(m.encode_us);
        send_to_arrival_us.push(d.arrival_us.saturating_sub(m.send_us));
        decode_us_v.push(d.decode_us);
        e2e_us_v.push(d.e2e_us);
    }

    // Frame interval stability from host send times.
    let mut intervals_us = Vec::new();
    for w in host_res.send_times_us.windows(2) {
        intervals_us.push(w[1].saturating_sub(w[0]));
    }
    let achieved_fps = if host_res.send_times_us.len() >= 2 {
        let span = host_res
            .send_times_us
            .last()
            .unwrap()
            .saturating_sub(*host_res.send_times_us.first().unwrap());
        if span > 0 {
            (host_res.send_times_us.len() - 1) as f64 / (span as f64 / 1_000_000.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let decoded_fps = if decoded.len() >= 2 {
        let span = decoded
            .last()
            .unwrap()
            .arrival_us
            .saturating_sub(decoded.first().unwrap().arrival_us);
        if span > 0 {
            (decoded.len() - 1) as f64 / (span as f64 / 1_000_000.0)
        } else {
            0.0
        }
    } else {
        0.0
    };

    // CPU% over the streaming window (first send -> end of decode loop).
    let start_us = window.start_us.load(Ordering::SeqCst);
    let start_ticks = window.start_ticks.load(Ordering::SeqCst);
    let cpu_pct = match (start_ticks, end_ticks) {
        (st, Some(et)) if st > 0 && et >= st && end_us > start_us => {
            let delta_s = (et - st) as f64 / clock_tck();
            let elapsed_s = (end_us - start_us) as f64 / 1_000_000.0;
            Some(round3(delta_s / elapsed_s * 100.0))
        }
        _ => None,
    };

    let loss_pct = if host_res.frames_sent > 0 {
        let missing = host_res
            .frames_sent
            .saturating_sub(decoded.len() as u64);
        round3(missing as f64 / host_res.frames_sent as f64 * 100.0)
    } else {
        0.0
    };

    let width = if host_res.width > 0 {
        host_res.width
    } else {
        match args.source {
            SourceKind::Synthetic { width, .. } => width,
            SourceKind::X11 => 0,
        }
    };
    let height = if host_res.height > 0 {
        host_res.height
    } else {
        match args.source {
            SourceKind::Synthetic { height, .. } => height,
            SourceKind::X11 => 0,
        }
    };
    let source_label = match args.source {
        SourceKind::Synthetic { .. } => "synthetic",
        SourceKind::X11 => "x11",
    };

    let notes = vec![
        "single process: host thread and controller main thread; same monotonic clock"
            .to_string(),
        "glass-to-glass estimate = decoded-frame-ready wallclock minus capture-start timestamp read from pixel strip".to_string(),
        "send->decode arrival includes write_video drain (RTP packetize + crypto + UDP send) and str0m depayload".to_string(),
        "CPU% covers first-send -> end-of-decode window from /proc/self/stat; RSS is process VmRSS/VmHWM".to_string(),
        format!("impairment applied: {impaired_applied} (tc netem on lo: 3% loss + 40ms delay = ~80ms RTT when true)"),
    ];

    let value = json!({
        "harness": "taily-bench",
        "timestamp_utc": timestamp_utc(),
        "config": {
            "source": source_label,
            "width": width,
            "height": height,
            "target_fps": args.fps,
            "frames_requested": args.frames,
            "bitrate_kbps": args.bitrate_kbps,
            "impaired": impaired_applied,
            "impairment": if impaired_applied {
                Value::String("tc netem dev lo: loss 3%, delay 40ms (~80ms RTT)".into())
            } else if args.impair {
                Value::String("requested but skipped (sudo -n/tc unavailable)".into())
            } else {
                Value::Null
            },
        },
        "totals": {
            "frames_sent": host_res.frames_sent,
            "samples_received": samples_received,
            "frames_decoded": decoded.len(),
            "keyframes": host_res.keyframes,
            "bytes_sent": host_res.bytes_sent,
            "loss_pct": loss_pct,
            "achieved_fps": round3(achieved_fps),
            "decoded_fps": round3(decoded_fps),
            "streaming_elapsed_s": if end_us > start_us {
                round3((end_us - start_us) as f64 / 1_000_000.0)
            } else {
                0.0
            },
            "cpu_pct": cpu_pct,
            "rss_kb": final_rss_kb,
            "rss_peak_kb": hwm_kb,
            "rss_sampled_peak_kb": sampled_peak_kb,
        },
        "latency_ms": {
            "capture_to_encode": ms_stats(&capture_to_encode_us),
            "encode": ms_stats(&encode_us_v),
            "send_to_decode_arrival": ms_stats(&send_to_arrival_us),
            "decode": ms_stats(&decode_us_v),
            "end_to_end": ms_stats(&e2e_us_v),
        },
        "host_stage_ms": {
            "capture": ms_stats(&host_res.capture_us),
            "encode": ms_stats(&host_res.encode_us),
            "send": ms_stats(&host_res.send_dur_us),
        },
        "frame_interval_ms": ms_stats(&intervals_us),
        "integrity": {
            "strip_mismatches": strip_mismatch,
            "corrupt_strip_frames": corrupt_strip,
        },
        "host_error": host_res.error,
        "notes": notes,
    });

    Ok(value)
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("taily-bench: {e}");
            std::process::exit(2);
        }
    };
    let out_path = args.out.clone();
    let impaired_req = args.impair;
    let report = match run(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("taily-bench: failed: {e}");
            std::process::exit(1);
        }
    };

    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let pretty = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
    if let Err(e) = fs::write(&out_path, format!("{pretty}\n")) {
        eprintln!("taily-bench: write {}: {e}", out_path.display());
        std::process::exit(1);
    }

    let cfg = &report["config"];
    let tot = &report["totals"];
    let lat = &report["latency_ms"];
    let fnum = |v: &Value| -> String {
        if v.is_null() {
            "N/A".into()
        } else {
            v.to_string()
        }
    };
    println!("=== taily-bench loopback ===");
    println!(
        "source={} {}x{} target_fps={} frames={} bitrate_kbps={}",
        cfg["source"].as_str().unwrap_or("?"),
        cfg["width"],
        cfg["height"],
        cfg["target_fps"],
        cfg["frames_requested"],
        cfg["bitrate_kbps"]
    );
    println!(
        "impaired={} (requested={})",
        cfg["impaired"], impaired_req
    );
    println!(
        "sent={} decoded={} loss={}% achieved_fps={} decoded_fps={}",
        tot["frames_sent"],
        tot["frames_decoded"],
        tot["loss_pct"],
        tot["achieved_fps"],
        tot["decoded_fps"]
    );
    for (name, key) in [
        ("capture->encode", "capture_to_encode"),
        ("encode", "encode"),
        ("send->arrival", "send_to_decode_arrival"),
        ("decode", "decode"),
        ("end-to-end", "end_to_end"),
    ] {
        let s = &lat[key];
        println!(
            "{name:16} p50={}ms p95={}ms p99={}ms max={}ms (n={})",
            fnum(&s["p50"]),
            fnum(&s["p95"]),
            fnum(&s["p99"]),
            fnum(&s["max"]),
            s["n"]
        );
    }
    println!(
        "cpu={}% rss_peak={} KiB bytes_sent={}",
        fnum(&tot["cpu_pct"]),
        tot["rss_peak_kb"],
        tot["bytes_sent"]
    );
    println!("wrote {}", out_path.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_roundtrip_survives_bgra_frame() {
        let w = 1024;
        let h = 64;
        let strip = Strip::new(w, h);
        let mut frame = Frame {
            bgra: vec![0u8; (w * h * 4) as usize],
            width: w,
            height: h,
            stride: w * 4,
            keyframe_hint: false,
        };
        let idx = 123_456_789u64;
        let ts = 9_876_543_210u64;
        strip.stamp(&mut frame, 0, idx);
        strip.stamp(&mut frame, 1, ts);
        assert_eq!(strip.read(&frame, 0), idx);
        assert_eq!(strip.read(&frame, 1), ts);
    }

    #[test]
    fn synthetic_frame_has_expected_layout_and_stamped_bits() {
        let mut src = Source::new(SourceKind::Synthetic {
            width: 1280,
            height: 720,
        })
        .unwrap();
        assert_eq!(src.dimensions(), (1280, 720));
        let frame = src.capture(42, 1_234_567).unwrap();
        assert_eq!(frame.bgra.len(), 1280 * 720 * 4);
        assert!(frame.bgra.chunks_exact(4).all(|p| p[3] == 255));
        let strip = Strip::new(1280, 720);
        assert_eq!(strip.read(&frame, 0), 42);
        assert_eq!(strip.read(&frame, 1), 1_234_567);
    }

    #[test]
    fn ms_stats_percentiles_and_empty() {
        let empty = ms_stats(&[]);
        assert_eq!(empty["n"], 0);
        assert!(empty["p50"].is_null());
        let vals: Vec<u64> = (1..=100).map(|i| i * 1000).collect();
        let s = ms_stats(&vals);
        assert_eq!(s["n"], 100);
        assert!((s["p50"].as_f64().unwrap() - 50.0).abs() < 0.001);
        assert!((s["p99"].as_f64().unwrap() - 99.0).abs() < 0.001);
        assert!((s["max"].as_f64().unwrap() - 100.0).abs() < 0.001);
    }
}
