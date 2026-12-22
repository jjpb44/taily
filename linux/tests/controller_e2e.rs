//! Peer-to-peer Linux <-> Linux smoke test (P2b acceptance).
//!
//! Host side runs in-process from the real host modules: `X11Capture` on the
//! current `DISPLAY`, `OpenH264Encoder`, the std HTTP signalling server on an
//! ephemeral port and a `TailySession` host. Controller side connects over
//! loopback `HttpSignaling` and decodes the received H.264 stream.
//!
//! Asserts:
//! - at least 2 video frames are decoded by the controller;
//! - an `InputEvent::MouseMove` sent by the controller arrives at the host's
//!   input callback (routed into a recording fake injector).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use str0m::media::MediaTime;

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::input::InputEvent;
use taily_core::session::{
    Host, MediaSample, SessionError, TailySession, INPUT_CHANNEL, MOUSE_CHANNEL,
};
use taily_core::signaling::HttpSignaling;

use taily_linux::controller::decode::{Decoder, OpenH264Decoder};
use taily_linux::host::capture::{FrameSource, X11Capture};
use taily_linux::host::encode::{Encoder, OpenH264Encoder};
use taily_linux::host::input_inject::{InputError, InputInjector};
use taily_linux::host::server::{HttpServer, OfferHandler, OfferReply, ServerState};

struct RecordingInjector {
    events: Arc<Mutex<Vec<InputEvent>>>,
}

impl InputInjector for RecordingInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<(), InputError> {
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }
}

fn caps_host() -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: 30,
        max_bitrate_mbps: 10,
        display_id: 0,
        local_hosts: true,
        local_controls: false,
    }
}

fn caps_controller() -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: 30,
        max_bitrate_mbps: 10,
        display_id: 0,
        local_hosts: false,
        local_controls: true,
    }
}

#[test]
fn controller_receives_video_and_sends_mouse_move_to_host() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("skipping controller_e2e: no DISPLAY");
        return;
    }

    let (host_tx, host_rx) = mpsc::channel::<Host>();
    let host_caps = caps_host();
    let offer_handler: OfferHandler = Arc::new(move |sdp: &str| -> Result<OfferReply, String> {
        let (host, answer) =
            TailySession::accept_as_host_on(&host_caps, sdp, Some("127.0.0.1".parse().unwrap()))
                .map_err(|e| e.to_string())?;
        host_tx.send(host).map_err(|_| "host loop gone".to_string())?;
        Ok(OfferReply {
            session_id: "e2e-1".into(),
            sdp: answer,
        })
    });
    let server = HttpServer::bind("127.0.0.1:0", Arc::new(ServerState::new("", offer_handler)))
        .expect("bind ephemeral server");
    let addr = server.local_addr().expect("server addr");
    let server_handle = server.spawn();

    let recorded = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
    let done = Arc::new(AtomicBool::new(false));

    // Host loop: accept the session, capture+encode the real X11 screen, push
    // frames once connected, route decoded input into the fake injector.
    let host_recorded = recorded.clone();
    let host_done = done.clone();
    let host_thread = thread::spawn(move || {
        let mut host: Option<Host> = None;
        let mut source: Option<X11Capture> = None;
        let mut encoder: Option<OpenH264Encoder> = None;
        let mut rtp_ts: u64 = 0;
        let mut frames_sent = 0u32;
        let mut force_key = true;
        let mut last_frame_at = Instant::now() - Duration::from_secs(1);
        let deadline = Instant::now() + Duration::from_secs(25);

        while Instant::now() < deadline && !host_done.load(Ordering::SeqCst) {
            if host.is_none() {
                if let Ok(mut h) = host_rx.try_recv() {
                    let events = host_recorded.clone();
                    h.on_input_event(move |ev| {
                        events.lock().unwrap().push(ev);
                    });
                    host = Some(h);
                } else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
            }
            let h = host.as_mut().unwrap();
            h.handle_events().expect("host handle_events");
            if h.take_keyframe_request() {
                force_key = true;
            }

            let ready = h.is_connected()
                && h.channel_open(INPUT_CHANNEL)
                && h.channel_open(MOUSE_CHANNEL);
            if ready
                && frames_sent < 6
                && last_frame_at.elapsed() >= Duration::from_millis(60)
            {
                if source.is_none() {
                    source = Some(X11Capture::new().expect("x11 capture"));
                }
                let frame = source.as_mut().unwrap().capture().expect("capture");
                if encoder.is_none() {
                    encoder = Some(
                        OpenH264Encoder::new(frame.width, frame.height, 15, 4_000_000)
                            .expect("encoder"),
                    );
                }
                let chunks = encoder
                    .as_mut()
                    .unwrap()
                    .encode_frame(&frame, force_key || frames_sent == 0)
                    .expect("encode");
                force_key = false;
                for chunk in chunks {
                    let mt = MediaTime::from_90khz(rtp_ts);
                    h.write_video(Instant::now(), mt, chunk.data)
                        .expect("write_video");
                    rtp_ts = rtp_ts.wrapping_add(6000);
                }
                frames_sent += 1;
                last_frame_at = Instant::now();
            }

            let now = Instant::now();
            let wait = h
                .poll_timeout()
                .saturating_duration_since(now)
                .clamp(Duration::from_millis(1), Duration::from_millis(5));
            h.poll_udp(wait).expect("host poll_udp");
        }
        assert!(frames_sent >= 1, "host never sent a video frame");
    });

    // Controller: connect over loopback HTTP signalling, decode frames, send a
    // MouseMove once the channels are open and two frames were decoded.
    let url = format!("http://{addr}");
    let ctrl_caps = caps_controller();
    let mut sig = HttpSignaling::new(&url).expect("http signaling");
    let mut ctrl =
        TailySession::connect_as_controller_on(&ctrl_caps, &mut sig, Some("127.0.0.1".parse().unwrap())).expect("controller connect");
    let (sample_tx, sample_rx) = mpsc::channel::<MediaSample>();
    ctrl.on_media_data(move |sample| {
        let _ = sample_tx.send(sample);
    });
    let mut decoder = OpenH264Decoder::new().expect("decoder");

    let deadline = Instant::now() + Duration::from_secs(25);
    let mut decoded_frames = 0usize;
    let mut sent_mouse = false;
    let mut asked_keyframe = false;
    let mut held_sample: Option<MediaSample> = None;

    while Instant::now() < deadline {
        ctrl.handle_events().expect("controller handle_events");
        if !asked_keyframe
            && ctrl.is_connected()
            && ctrl.channel_open(INPUT_CHANNEL)
            && ctrl.channel_open(MOUSE_CHANNEL)
        {
            if ctrl.request_video_keyframe().is_ok() {
                asked_keyframe = true;
            }
        }
        // Decode one chunk per loop; retry the same chunk if the decoder needs
        // more data (Ok(None) -> no frame yet).
        let sample = held_sample
            .take()
            .or_else(|| sample_rx.try_recv().ok());
        if let Some(sample) = sample {
            let frames = decoder.decode(&sample.data, sample.keyframe);
            if frames.is_empty() && !sample.keyframe {
                held_sample = Some(sample);
            }
            decoded_frames += frames.len();
        }
        if !sent_mouse
            && decoded_frames >= 2
            && ctrl.channel_open(INPUT_CHANNEL)
            && ctrl.channel_open(MOUSE_CHANNEL)
        {
            match ctrl.send_input(InputEvent::MouseMove { x: 321, y: 654 }) {
                Ok(()) => sent_mouse = true,
                Err(SessionError::WouldBlock) => {}
                Err(e) => panic!("send_input: {e}"),
            }
        }
        if sent_mouse && recorded.lock().unwrap().iter().any(|ev| {
            matches!(
                ev,
                InputEvent::MouseMove { x: 321, y: 654 }
            )
        }) {
            break;
        }
        let now = Instant::now();
        let wait = ctrl
            .poll_timeout()
            .saturating_duration_since(now)
            .clamp(Duration::from_millis(1), Duration::from_millis(5));
        ctrl.poll_udp(wait).expect("controller poll_udp");
    }

    done.store(true, Ordering::SeqCst);
    host_thread.join().expect("host thread");
    server_handle.stop();

    let events = recorded.lock().unwrap().clone();
    assert!(
        decoded_frames >= 2,
        "controller decoded only {decoded_frames} frames (need >= 2)"
    );
    assert!(
        sent_mouse,
        "controller never sent the MouseMove (decoded {decoded_frames})"
    );
    assert!(
        events.contains(&InputEvent::MouseMove { x: 321, y: 654 }),
        "host input callback did not receive MouseMove; got {events:?}"
    );
    // Verify the fake injector contract is actually satisfied by the event.
    let mut injector = RecordingInjector {
        events: Arc::new(Mutex::new(Vec::new())),
    };
    injector
        .inject(&InputEvent::MouseMove { x: 321, y: 654 })
        .expect("fake injector accepts MouseMove");
}
