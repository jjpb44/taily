//! `taily-hostd`: Linux desktop host daemon (P2a MVP).
//!
//! Threads:
//! 1. capture  — screen frames at `fps`
//! 2. encode   — BGRA -> I420 -> openh264 Annex-B access units
//! 3. HTTP     — `POST /api/auth`, `POST /api/offer`, `GET /api/status`
//! 4. driver   — main thread: str0m sans-I/O poll loop for each accepted
//!               session, broadcasts encoded chunks to video tracks (90 kHz
//!               RTP timestamps), drains input events into the injector.

use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use str0m::media::MediaTime;

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::input::InputEvent;
use taily_core::session::{Host, TailySession, INPUT_CHANNEL};
use taily_linux::host::capture::{self, Frame};
use taily_linux::host::config::HostConfig;
use taily_linux::host::encode::{EncodedChunk, Encoder, OpenH264Encoder};
use taily_linux::host::input_inject;
use taily_linux::host::server::{HttpServer, OfferHandler, OfferReply, ServerState};

struct SessionState {
    host: Host,
    rtp_ts: u64,
}

fn main() -> ExitCode {
    let config = match HostConfig::load_default() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("taily-hostd: config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let fps = config.fps.max(1);
    let mut source = match capture::open_default() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("taily-hostd: capture open failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut injector = match input_inject::open_default() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("taily-hostd: input open failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let (frame_tx, frame_rx) = mpsc::sync_channel::<Frame>(2);
    let (chunk_tx, chunk_rx) = mpsc::channel::<EncodedChunk>();
    let (key_req_tx, key_req_rx) = mpsc::channel::<()>();
    let (host_tx, host_rx) = mpsc::channel::<Host>();
    let (input_tx, input_rx) = mpsc::channel::<InputEvent>();

    // Capture thread: paced to target fps, drops frames when the encoder lags.
    let frame_dur = Duration::from_secs_f64(1.0 / fps as f64);
    thread::spawn(move || loop {
        let start = Instant::now();
        match source.capture() {
            Ok(frame) => {
                let _ = frame_tx.try_send(frame);
            }
            Err(e) => {
                eprintln!("capture error: {e}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        let elapsed = start.elapsed();
        if elapsed < frame_dur {
            thread::sleep(frame_dur - elapsed);
        }
    });

    // Encode thread: lazy encoder init from the first frame's dimensions.
    let key_req_tx_events = key_req_tx.clone();
    let bitrate_bps = config.bitrate_kbps.saturating_mul(1000);
    thread::spawn(move || {
        let mut encoder: Option<OpenH264Encoder> = None;
        let mut first = true;
        while let Ok(frame) = frame_rx.recv() {
            if encoder.is_none() {
                match OpenH264Encoder::new(frame.width, frame.height, fps, bitrate_bps) {
                    Ok(enc) => {
                        eprintln!(
                            "taily-hostd: encoder ready {}x{} @ {}fps {}kbps",
                            frame.width, frame.height, fps, bitrate_bps / 1000
                        );
                        encoder = Some(enc);
                    }
                    Err(e) => {
                        eprintln!("encoder init failed: {e}");
                        continue;
                    }
                }
            }
            let force = first || key_req_rx.try_recv().is_ok();
            match encoder.as_mut().unwrap().encode_frame(&frame, force) {
                Ok(chunks) => {
                    first = false;
                    for chunk in chunks {
                        if chunk_tx.send(chunk).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => eprintln!("encode error: {e}"),
            }
        }
    });

    // Negotiated session caps advertised for accepted offers.
    let caps = SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: fps.min(u16::MAX as u32) as u16,
        max_bitrate_mbps: (config.bitrate_kbps / 1000).max(1).min(u16::MAX as u32) as u16,
        display_id: 0,
        local_hosts: true,
        local_controls: false,
    };

    let session_counter = Arc::new(AtomicU64::new(1));
    let session_count = Arc::new(AtomicU64::new(0));
    let offer_handler: OfferHandler = {
        let host_tx = host_tx.clone();
        let counter = session_counter.clone();
        let caps = caps.clone();
        Arc::new(move |sdp: &str| -> Result<OfferReply, String> {
            let (host, answer) =
                TailySession::accept_as_host(&caps, sdp).map_err(|e| e.to_string())?;
            let id = counter.fetch_add(1, Ordering::SeqCst);
            host_tx
                .send(host)
                .map_err(|_| "driver thread stopped".to_string())?;
            Ok(OfferReply {
                session_id: format!("taily-{id}"),
                sdp: answer,
            })
        })
    };

    let status_count = session_count.clone();
    let status_fps = fps;
    let status_codec = config.codec.clone();
    let state = Arc::new(
        ServerState::new(config.token.clone(), offer_handler).with_status_extra(move || {
            serde_json::json!({
                "fps": status_fps,
                "codec": status_codec,
                "sessions": status_count.load(Ordering::SeqCst),
            })
        }),
    );

    let listen_addr = format!("{}:{}", config.bind, config.port);
    let server = match HttpServer::bind(&listen_addr, state) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("taily-hostd: bind {listen_addr} failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let addr = server.local_addr().expect("server addr");
    let _server_handle = server.spawn();

    println!(
        "taily-hostd: listening on http://{addr} (fps={fps}, codec={}, auth={})",
        config.codec,
        if config.token.is_empty() { "off" } else { "token" }
    );
    if config.codec != "h264" {
        eprintln!(
            "taily-hostd: warning: config codec `{}` not implemented, encoding H.264",
            config.codec
        );
    }

    let mut sessions: Vec<SessionState> = Vec::new();
    let rtp_step = ((90_000u32 / fps).max(1)) as u64;

    loop {
        // Accept sessions created by the HTTP offer handler.
        while let Ok(mut host) = host_rx.try_recv() {
            let tx = input_tx.clone();
            host.on_input_event(move |ev| {
                let _ = tx.send(ev);
            });
            sessions.push(SessionState { host, rtp_ts: 0 });
            session_count.fetch_add(1, Ordering::SeqCst);
            let _ = key_req_tx.send(());
        }

        // Broadcast freshly encoded chunks to every connected session.
        while let Ok(chunk) = chunk_rx.try_recv() {
            for s in sessions.iter_mut() {
                if s.host.is_connected() && s.host.channel_open(INPUT_CHANNEL) {
                    let mt = MediaTime::from_90khz(s.rtp_ts);
                    if let Err(e) =
                        s.host
                            .write_video(Instant::now(), mt, chunk.data.clone())
                    {
                        eprintln!("write_video: {e}");
                    }
                    s.rtp_ts = s.rtp_ts.wrapping_add(rtp_step);
                }
            }
        }

        // Decoded remote input -> local desktop injection.
        while let Ok(ev) = input_rx.try_recv() {
            if let Err(e) = injector.inject(&ev) {
                eprintln!("input inject: {e}");
            }
        }

        // Sans-I/O str0m drivers.
        for s in sessions.iter_mut() {
            if let Err(e) = s.host.handle_events() {
                eprintln!("host events: {e}");
            }
            if s.host.take_keyframe_request() {
                let _ = key_req_tx_events.send(());
            }
            let now = Instant::now();
            let wait = s
                .host
                .poll_timeout()
                .saturating_duration_since(now)
                .clamp(Duration::from_millis(1), Duration::from_millis(5));
            if let Err(e) = s.host.poll_udp(wait) {
                eprintln!("host udp: {e}");
            }
        }

        if sessions.is_empty() {
            thread::sleep(Duration::from_millis(5));
        }
    }
}
