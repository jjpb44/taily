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

use crate::controller::decode::{Decoder, OpenH264Decoder, OpenH265Decoder};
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

    let (decoded_tx, decoded_rx) = mpsc::sync_channel::<Frame>(4);

    // Decode inside the media callback; the session loop drains frames.
    let mut decoder: Box<dyn Decoder> = match watch.codec {
        Codec::H264 => Box::new(
            OpenH264Decoder::new().map_err(|e| format!("h264 decoder: {e}"))?,
        ),
        Codec::H265 => Box::new(OpenH265Decoder::new()),
    };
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
