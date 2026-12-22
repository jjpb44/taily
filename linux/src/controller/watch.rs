//! `taily watch` implementation split out of the CLI so it can be shared by
//! the GUI binary (`taily`, built with the `gui` feature) and the headless
//! binary (`taily-hostless`, built without winit/softbuffer).
//!
//! ```text
//! taily watch <url> [--fps N] [--codec h264|h265] [--headless]
//! ```

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::session::{Controller, TailySession, MOUSE_CHANNEL};
use taily_core::signaling::HttpSignaling;

use crate::controller::decode::{Decoder, DecoderFactory};
use crate::frame::Frame;

pub struct WatchArgs {
    pub url: String,
    pub fps: u32,
    pub codec: Codec,
    pub headless: bool,
}

pub fn parse_watch_args(args: &[String]) -> Result<WatchArgs, String> {
    let mut url: Option<String> = None;
    let mut fps: u32 = 30;
    let mut codec = Codec::H264;
    let mut headless = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fps" => {
                i += 1;
                let v = args.get(i).ok_or("--fps needs a value")?;
                fps = v.parse::<u32>().map_err(|_| format!("bad --fps `{v}`"))?;
                if fps == 0 {
                    return Err("--fps must be >= 1".into());
                }
            }
            "--codec" => {
                i += 1;
                let v = args.get(i).ok_or("--codec needs a value")?;
                codec = match v.as_str() {
                    "h264" | "H264" => Codec::H264,
                    "h265" | "H265" | "hevc" | "HEVC" => Codec::H265,
                    other => return Err(format!("unknown codec `{other}`")),
                };
            }
            "--headless" => headless = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown flag `{other}`"))
            }
            other => {
                if url.is_some() {
                    return Err(format!("unexpected argument `{other}`"));
                }
                url = Some(other.to_string());
            }
        }
        i += 1;
    }
    let url = url.ok_or("watch needs a host URL")?;
    Ok(WatchArgs {
        url,
        fps,
        codec,
        headless,
    })
}

pub fn controller_caps(codec: Codec, fps: u32) -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: fps.min(u16::MAX as u32) as u16,
        max_bitrate_mbps: 0,
        display_id: 0,
        local_hosts: false,
        local_controls: true,
    }
}

/// Video codecs advertised in an SDP document's `m=video` rtpmap lines.
pub fn sdp_video_codecs(sdp: &str) -> Vec<Codec> {
    let mut found = Vec::new();
    let mut in_video = false;
    for line in sdp.lines() {
        let line = line.trim();
        if line.starts_with("m=") {
            in_video = line.starts_with("m=video ");
            continue;
        }
        if !in_video {
            continue;
        }
        let Some(rest) = line.strip_prefix("a=rtpmap:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let _pt = parts.next();
        let Some(name) = parts.next().and_then(|c| c.split('/').next()) else {
            continue;
        };
        let codec = match name.to_ascii_uppercase().as_str() {
            "H264" => Codec::H264,
            "H265" | "HEVC" => Codec::H265,
            _ => continue,
        };
        if !found.contains(&codec) {
            found.push(codec);
        }
    }
    found
}

fn codec_label(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "H264",
        Codec::H265 => "H265",
    }
}

fn codec_cli(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "h264",
        Codec::H265 => "h265",
    }
}

/// Guard against black-screen decode failures: if the host answer SDP
/// advertises a video codec set without the requested one, fail with a clear
/// hint instead of feeding the wrong bitstream to the decoder.
pub fn check_answer_codec(requested: Codec, answer_sdp: &str) -> Result<(), String> {
    let offered = sdp_video_codecs(answer_sdp);
    if offered.is_empty() || offered.contains(&requested) {
        return Ok(());
    }
    let names = offered
        .iter()
        .map(|c| codec_label(*c))
        .collect::<Vec<_>>()
        .join("/");
    if offered.contains(&Codec::H265) {
        return Err(format!(
            "host answer advertises {names}; requested {} — host streams H265; pass --codec h265",
            codec_label(requested)
        ));
    }
    if offered.contains(&Codec::H264) {
        return Err(format!(
            "host answer advertises {names}; requested {} — host streams H264; pass --codec h264",
            codec_label(requested)
        ));
    }
    Err(format!(
        "host answer advertises {names}; requested {} is not offered",
        codec_label(requested)
    ))
}

/// Guard using the host `/api/status` JSON (helps older hosts that answer with
/// an SDP codec list but stream their own configured codec). Prefers
/// `negotiatedCodec`, else falls back to `codec`.
pub fn check_status_codec(requested: Codec, status_json: &str) -> Result<(), String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(status_json) else {
        return Ok(());
    };
    let host_codec = value
        .get("negotiatedCodec")
        .and_then(|v| v.as_str())
        .or_else(|| value.get("codec").and_then(|v| v.as_str()));
    let Some(host_codec) = host_codec else {
        return Ok(());
    };
    let reported = match host_codec.to_ascii_lowercase().as_str() {
        "h264" => Codec::H264,
        "h265" | "hevc" => Codec::H265,
        _ => return Ok(()),
    };
    if reported == requested {
        return Ok(());
    }
    Err(format!(
        "host streams {} (/api/status codec={host_codec}); requested {} — pass --codec {}",
        codec_label(reported),
        codec_label(requested),
        codec_cli(reported)
    ))
}

/// Headless output path: `/tmp/taily-view-{n}.ppm`.
fn ppm_path(n: u32) -> PathBuf {
    std::env::temp_dir().join(format!("taily-view-{n}.ppm"))
}

/// Number of frames written before `--headless` exits.
const HEADLESS_FRAMES: u32 = 5;

/// `taily watch` entry point (GUI unless `--headless`).
pub fn cmd_watch(args: &[String]) -> Result<(), String> {
    let mut watch = parse_watch_args(args)?;
    if !watch.headless && !cfg!(feature = "gui") {
        return Err(
            "taily was built without the `gui` feature (no winit); pass --headless".into(),
        );
    }
    watch.headless = watch.headless || !cfg!(feature = "gui");
    run_watch(watch)
}

/// `taily-hostless` entry point: always headless, no window code linked.
pub fn cmd_watch_headless(args: &[String]) -> Result<(), String> {
    let mut watch = parse_watch_args(args)?;
    watch.headless = true;
    run_watch(watch)
}

fn run_watch(watch: WatchArgs) -> Result<(), String> {
    let caps = controller_caps(watch.codec, watch.fps);

    let mut sig = HttpSignaling::new(&watch.url).map_err(|e| format!("signaling: {e}"))?;
    let mut ctrl = TailySession::connect_as_controller(&caps, &mut sig)
        .map_err(|e| format!("connect {}: {e}", watch.url))?;
    if let Some(id) = sig.session_id() {
        eprintln!("taily: session {id} established");
    }
    if let Some(answer) = ctrl.remote_sdp() {
        check_answer_codec(watch.codec, answer)?;
    }
    if let Ok(status) = sig.status_json() {
        check_status_codec(watch.codec, &status)?;
    }

    let (decoded_tx, decoded_rx) = mpsc::sync_channel::<Frame>(4);

    // Decode inside the media callback; the session loop drains frames.
    // DecoderFactory picks VA-API when available (H264/H265), else falls back
    // to openh264 for H264 and errors clearly for H265.
    let mut decoder: Box<dyn Decoder> = DecoderFactory::best(watch.codec)
        .map_err(|e| format!("{} decoder: {e}", codec_label(watch.codec)))?;
    let dec_tx = decoded_tx.clone();
    ctrl.on_media_data(move |sample| {
        let frames = decoder.decode(&sample.data, sample.keyframe);
        for f in frames {
            let _ = dec_tx.try_send(f);
        }
    });
    drop(decoded_tx);

    if watch.headless {
        return watch_headless(&mut ctrl, decoded_rx);
    }

    #[cfg(feature = "gui")]
    {
        use crate::controller::window::{run_viewer, SharedFrame};
        use std::sync::atomic::Ordering;
        use std::thread;

        let frames = Arc::new(SharedFrame::new());
        let (input_tx, input_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        let session_frames = frames.clone();
        let session_stop = stop.clone();
        let session = thread::spawn(move || {
            session_loop(
                &mut ctrl,
                decoded_rx,
                input_rx,
                |f| session_frames.set(f),
                &session_stop,
                None,
            );
        });

        let view_result = run_viewer(frames, input_tx);
        stop.store(true, Ordering::SeqCst);
        let _ = session.join();
        view_result
    }
    #[cfg(not(feature = "gui"))]
    {
        unreachable!("headless forced when `gui` feature is off")
    }
}

fn watch_headless(
    ctrl: &mut Controller,
    decoded_rx: mpsc::Receiver<Frame>,
) -> Result<(), String> {
    let mut written = 0u32;
    let done = Arc::new(AtomicBool::new(false));
    session_loop(
        ctrl,
        decoded_rx,
        mpsc::channel().1,
        |frame| {
            if written < HEADLESS_FRAMES {
                let path = ppm_path(written);
                if let Err(e) = std::fs::write(&path, frame.to_ppm()) {
                    eprintln!("taily: write {}: {e}", path.display());
                } else {
                    println!("{}", path.display());
                }
                written += 1;
            }
        },
        &done,
        Some(HEADLESS_FRAMES as usize),
    );
    if written == 0 {
        return Err("no frames decoded".into());
    }
    Ok(())
}

/// Drive the controller until `stop` is set (window mode) or `max_frames`
/// frames were emitted (headless mode), with a hard 30 s deadline.
fn session_loop(
    ctrl: &mut Controller,
    decoded_rx: mpsc::Receiver<Frame>,
    input_rx: mpsc::Receiver<taily_core::input::InputEvent>,
    mut on_frame: impl FnMut(Frame),
    stop: &AtomicBool,
    max_frames: Option<usize>,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut frames = 0usize;
    let mut asked_keyframe = false;
    let mut last_frame_at = Instant::now();
    loop {
        if stop.load(std::sync::atomic::Ordering::SeqCst) || Instant::now() > deadline {
            break;
        }
        if let Err(e) = ctrl.handle_events() {
            eprintln!("taily: session events: {e}");
            break;
        }
        if !asked_keyframe && ctrl.is_connected() && ctrl.channel_open(MOUSE_CHANNEL) {
            if ctrl.request_video_keyframe().is_ok() {
                asked_keyframe = true;
            }
        }
        while let Ok(frame) = decoded_rx.try_recv() {
            frames += 1;
            last_frame_at = Instant::now();
            on_frame(frame);
            if let Some(max) = max_frames {
                if frames >= max {
                    return;
                }
            }
        }
        // Re-request a keyframe if the stream stalls after connecting.
        if asked_keyframe
            && frames > 0
            && last_frame_at.elapsed() > Duration::from_secs(2)
        {
            let _ = ctrl.request_video_keyframe();
            last_frame_at = Instant::now();
        }
        while let Ok(ev) = input_rx.try_recv() {
            match ctrl.send_input(ev) {
                Ok(()) => {}
                Err(taily_core::session::SessionError::WouldBlock) => {}
                Err(e) => eprintln!("taily: send input: {e}"),
            }
        }
        let now = Instant::now();
        let wait = ctrl
            .poll_timeout()
            .saturating_duration_since(now)
            .clamp(Duration::from_millis(1), Duration::from_millis(8));
        if let Err(e) = ctrl.poll_udp(wait) {
            eprintln!("taily: session udp: {e}");
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER_H264: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=rtpmap:96 H264/90000\r\n";
    const ANSWER_H265: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=rtpmap:102 H265/90000\r\n";
    const ANSWER_BOTH: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 102\r\na=rtpmap:96 H264/90000\r\na=rtpmap:102 H265/90000\r\n";

    #[test]
    fn answer_guard_accepts_matching_codec() {
        assert!(check_answer_codec(Codec::H264, ANSWER_H264).is_ok());
        assert!(check_answer_codec(Codec::H265, ANSWER_H265).is_ok());
        assert!(check_answer_codec(Codec::H264, ANSWER_BOTH).is_ok());
    }

    #[test]
    fn answer_guard_rejects_h265_host_for_h264_request() {
        let err = check_answer_codec(Codec::H264, ANSWER_H265).unwrap_err();
        assert!(err.contains("H265"), "error must name H265: {err}");
        assert!(err.contains("--codec h265"), "error must suggest flag: {err}");
    }

    #[test]
    fn answer_guard_rejects_h264_host_for_h265_request() {
        let err = check_answer_codec(Codec::H265, ANSWER_H264).unwrap_err();
        assert!(err.contains("H264"), "error must name H264: {err}");
        assert!(err.contains("--codec h264"), "error must suggest flag: {err}");
    }

    #[test]
    fn status_guard_flags_old_host_configured_hevc() {
        let status = r#"{"ok":true,"codec":"h265"}"#;
        let err = check_status_codec(Codec::H264, status).unwrap_err();
        assert!(err.contains("H265") && err.contains("--codec h265"), "{err}");
        assert!(check_status_codec(Codec::H265, status).is_ok());
    }

    #[test]
    fn status_guard_prefers_negotiated_codec_over_config() {
        let status = r#"{"ok":true,"codec":"h265","negotiatedCodec":"h264"}"#;
        assert!(check_status_codec(Codec::H264, status).is_ok());
        assert!(check_status_codec(Codec::H265, status).is_err());
        // Missing/invalid JSON never blocks watch.
        assert!(check_status_codec(Codec::H264, "not json").is_ok());
    }
}
