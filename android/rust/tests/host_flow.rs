//! Host-side tests for the Android Rust crate (no Android runtime / JNI VM).
//!
//! Drive the real `Engine`/`HostRuntime` with a fake frame source and an
//! in-process or loopback HTTP controller, recording input through the
//! `InputCallback` trait (the same seam JNI uses to call Kotlin).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::input::{DpadDir, InputEvent};
use taily_core::session::{Controller, SessionError, TailySession, INPUT_CHANNEL, MOUSE_CHANNEL};
use taily_core::signaling::{HttpSignaling, InProcessSignaling};

use taily_android::config::HostConfig;
use taily_android::engine::{
    negotiate_codec, offered_video_codecs, Engine, InputCallback, OfferedCodecs,
};
use taily_android::runtime::HostRuntime;

struct RecordingCallback {
    events: Arc<Mutex<Vec<InputEvent>>>,
}

impl InputCallback for RecordingCallback {
    fn on_input(&self, event: &InputEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

struct FakeFrameSource {
    seq: u32,
}

impl FakeFrameSource {
    fn new() -> Self {
        Self { seq: 0 }
    }

    /// Annex-B access unit (IDR with marker bytes) — stands in for MediaCodec output.
    fn next_frame(&mut self) -> (Vec<u8>, bool) {
        let key = self.seq % 2 == 0;
        self.seq += 1;
        let mut nal = vec![0u8, 0, 0, 1, if key { 0x65 } else { 0x41 }, 0x88];
        nal.extend_from_slice(&self.seq.to_le_bytes());
        nal.extend_from_slice(&[0xAA; 16]);
        (nal, key)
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
        max_fps: 60,
        max_bitrate_mbps: 10,
        display_id: 0,
        local_hosts: true,
        local_controls: false,
    }
}

fn caps_controller() -> SessionCaps {
    caps_controller_codec(Codec::H264)
}

fn caps_controller_codec(codec: Codec) -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec,
            profile_id: None,
            packetization_mode: if codec == Codec::H264 { Some(1) } else { None },
        },
        audio: false,
        max_fps: 60,
        max_bitrate_mbps: 10,
        display_id: 0,
        local_hosts: false,
        local_controls: true,
    }
}

fn noop_sink() -> Arc<RecordingCallback> {
    Arc::new(RecordingCallback {
        events: Arc::new(Mutex::new(Vec::new())),
    })
}

fn connect_controller_offer(codec: Codec) -> (String, InProcessSignaling, thread::JoinHandle<Result<Controller, SessionError>>) {
    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();
    let ctrl_caps = caps_controller_codec(codec);
    let join = thread::spawn(move || {
        TailySession::connect_as_controller_on(
            &ctrl_caps,
            &mut ctrl_sig,
            Some("127.0.0.1".parse().unwrap()),
        )
    });
    let offer = host_sig.recv().expect("offer");
    (offer, host_sig, join)
}

fn drive_controller(ctrl: &mut Controller) -> Result<(), SessionError> {
    ctrl.handle_events()?;
    let now = Instant::now();
    let wait = ctrl
        .poll_timeout()
        .saturating_duration_since(now)
        .clamp(Duration::from_millis(1), Duration::from_millis(5));
    ctrl.poll_udp(wait).map(|_| ())
}

#[test]
fn engine_streams_fake_frames_and_decodes_input_to_callback() {
    let recorded = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
    let sink = Arc::new(RecordingCallback {
        events: recorded.clone(),
    });
    let mut engine = Engine::new_with_bind_ip(
        caps_host(),
        Some("127.0.0.1".parse().unwrap()),
        sink,
    );

    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();
    let frames_received = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let ctrl_frames = frames_received.clone();
    let ctrl_done = Arc::new(AtomicBool::new(false));
    let done = ctrl_done.clone();

    // Controller: connect via in-process signaling, collect media samples,
    // then send MouseMove (mouse channel) + DpadDir + Key (input channel).
    let ctrl_thread = thread::spawn(move || -> Controller {
        let mut ctrl =
            TailySession::connect_as_controller_on(
            &caps_controller(),
            &mut ctrl_sig,
            Some("127.0.0.1".parse().unwrap()),
        )
        .expect("connect");
        let ctrl_frames_cb = ctrl_frames.clone();
        ctrl.on_media_data(move |sample| {
            ctrl_frames_cb.lock().unwrap().push(sample.data.to_vec());
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut sent = false;
        while Instant::now() < deadline && !done.load(Ordering::SeqCst) {
            drive_controller(&mut ctrl).expect("drive controller");
            if !sent
                && ctrl.is_connected()
                && ctrl.channel_open(INPUT_CHANNEL)
                && ctrl.channel_open(MOUSE_CHANNEL)
                && ctrl_frames.lock().unwrap().len() >= 2
            {
                ctrl.send_input(InputEvent::MouseMove { x: 111, y: 222 })
                    .expect("send mouse move");
                ctrl.send_input(InputEvent::DpadDir(DpadDir::Right))
                    .expect("send dpad");
                ctrl.send_input(InputEvent::Key { code: 19, down: true })
                    .expect("send key");
                sent = true;
            }
            if sent && ctrl_frames.lock().unwrap().len() >= 3 {
                break;
            }
        }
        assert!(ctrl_frames.lock().unwrap().len() >= 2, "controller got no frames");
        ctrl
    });

    // Host: accept the offer through the engine, then pump + push frames.
    let offer = host_sig.recv().expect("offer");
    let answer = engine.accept_offer(&offer).expect("accept offer");
    host_sig.send(&answer).expect("send answer");

    let mut source = FakeFrameSource::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut frames_pushed = 0u32;
    let mut last_push = Instant::now() - Duration::from_secs(1);
    while Instant::now() < deadline {
        engine.pump(Duration::from_millis(2));
        let connected = engine.connected_sessions() > 0;
        if connected && last_push.elapsed() >= Duration::from_millis(60) {
            let (nal, key) = source.next_frame();
            engine.push_encoded(&nal, key).expect("push encoded");
            frames_pushed += 1;
            last_push = Instant::now();
        }
        let got = recorded.lock().unwrap();
        let got_input = got
            .iter()
            .any(|e| matches!(e, InputEvent::MouseMove { x: 111, y: 222 }))
            && got.iter().any(|e| matches!(e, InputEvent::DpadDir(DpadDir::Right)))
            && got
                .iter()
                .any(|e| matches!(e, InputEvent::Key { code: 19, down: true }));
        if got_input && frames_pushed >= 2 {
            ctrl_done.store(true, Ordering::SeqCst);
            break;
        }
    }
    ctrl_done.store(true, Ordering::SeqCst);
    let _ctrl = ctrl_thread.join().expect("controller thread");

    let frames = frames_received.lock().unwrap().clone();
    assert!(frames.len() >= 2, "controller received {} frames", frames.len());
    assert!(frames.iter().all(|f| !f.is_empty()), "empty media sample");
    assert!(
        frames.iter().any(|f| f.windows(4).any(|w| w == [0xAA, 0xAA, 0xAA, 0xAA])),
        "pushed fake frame payload did not reach controller"
    );

    let events = recorded.lock().unwrap().clone();
    assert!(
        events.contains(&InputEvent::MouseMove { x: 111, y: 222 }),
        "missing MouseMove in {events:?}"
    );
    assert!(
        events.contains(&InputEvent::DpadDir(DpadDir::Right)),
        "missing DpadDir in {events:?}"
    );
    assert!(
        events.contains(&InputEvent::Key { code: 19, down: true }),
        "missing Key in {events:?}"
    );
    assert!(engine.encoded_frames() >= 2);
}

#[test]
fn push_frame_bgra_validates_and_counts_raw_frames() {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::new(RecordingCallback { events: recorded });
    let mut engine = Engine::new(caps_host(), sink);

    // 4x2 RGBA_8888 with row padding: stride 24 bytes (16 real + 8 padding).
    let buf = vec![0u8; 24 * 2];
    assert_eq!(engine.push_frame_bgra(&buf, 4, 2, 24).unwrap(), 1);
    assert_eq!(engine.push_frame_bgra(&buf, 4, 2, 24).unwrap(), 2);
    assert_eq!(engine.raw_frames(), 2);
    assert_eq!(engine.encoded_frames(), 0, "raw push must not count as encoded");

    assert!(engine.push_frame_bgra(&buf, 0, 2, 24).is_err());
    assert!(engine.push_frame_bgra(&buf, 4, 2, 8).is_err(), "stride < width*4");
    assert!(engine.push_frame_bgra(&buf[..10], 4, 2, 24).is_err(), "short buffer");
    assert_eq!(engine.raw_frames(), 2, "failed pushes must not count");
}

#[test]
fn push_encoded_without_sessions_counts_only() {
    let sink = Arc::new(RecordingCallback {
        events: Arc::new(Mutex::new(Vec::new())),
    });
    let mut engine = Engine::new(caps_host(), sink);
    assert_eq!(engine.push_encoded(&[0, 0, 0, 1, 0x65], true).unwrap(), 0);
    assert_eq!(engine.encoded_frames(), 1);
    assert_eq!(engine.take_keyframe_request(), false);
}

#[test]
fn runtime_http_offer_streams_frames_to_loopback_controller() {
    let recorded = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
    let sink = Arc::new(RecordingCallback {
        events: recorded.clone(),
    });
    let config = HostConfig {
        bind: "127.0.0.1".into(),
        port: 0,
        token: String::new(),
        codec: "h264".into(),
        max_fps: 30,
        max_bitrate_mbps: 10,
        audio: false,
        local_ip: Some("127.0.0.1".into()),
        local_ips: None,
    };
    let runtime = HostRuntime::start(config, sink).expect("start runtime");
    let url = format!("http://{}", runtime.local_addr());
    let mut sig = HttpSignaling::new(&url).expect("http signaling");
    let mut ctrl =
        TailySession::connect_as_controller_on(
        &caps_controller(),
        &mut sig,
        Some("127.0.0.1".parse().unwrap()),
    )
    .expect("connect");
    assert_eq!(sig.session_id().as_deref(), Some("taily-1"));

    let frames = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let ctrl_frames = frames.clone();
    ctrl.on_media_data(move |sample| {
        ctrl_frames.lock().unwrap().push(sample.data.to_vec());
    });

    let mut source = FakeFrameSource::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut sent_input = false;
    let mut last_push = Instant::now() - Duration::from_secs(1);
    while Instant::now() < deadline {
        drive_controller(&mut ctrl).expect("drive controller");
        if last_push.elapsed() >= Duration::from_millis(60) {
            let (nal, key) = source.next_frame();
            runtime.push_encoded(&nal, key).expect("push encoded");
            last_push = Instant::now();
        }
        if !sent_input
            && ctrl.channel_open(INPUT_CHANNEL)
            && frames.lock().unwrap().len() >= 2
        {
            ctrl.send_input(InputEvent::MouseMove { x: 9, y: 8 })
                .expect("send input");
            sent_input = true;
        }
        if sent_input
            && recorded
                .lock()
                .unwrap()
                .contains(&InputEvent::MouseMove { x: 9, y: 8 })
        {
            break;
        }
    }

    let status: serde_json::Value = serde_json::from_str(&runtime.status_json()).unwrap();
    assert_eq!(status["ok"], serde_json::json!(true));
    assert_eq!(status["version"], serde_json::json!(taily_android::TAILY_VERSION));
    assert_eq!(status["bindIp"], serde_json::json!("127.0.0.1"));
    assert!(status["ifaces"].is_array(), "ifaces must be an array: {status}");
    assert!(status["encodedFrames"].as_u64().unwrap() >= 2);
    // HTTP /api/status carries the same diagnostics (version/bindIp/ifaces).
    let http_status: serde_json::Value = {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(runtime.local_addr()).expect("connect status");
        s.write_all(b"GET /api/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .expect("write status");
        let mut raw = String::new();
        s.read_to_string(&mut raw).expect("read status");
        let body = raw.split("\r\n\r\n").nth(1).expect("http body");
        serde_json::from_str(body).expect("status json")
    };
    assert_eq!(http_status["ok"], serde_json::json!(true));
    assert_eq!(http_status["status"], serde_json::json!("ok"));
    assert_eq!(http_status["version"], serde_json::json!(taily_android::TAILY_VERSION));
    assert_eq!(http_status["bindIp"], serde_json::json!("127.0.0.1"));
    assert!(http_status["ifaces"].is_array(), "http ifaces missing: {http_status}");

    let got = frames.lock().unwrap().clone();
    assert!(got.len() >= 2, "controller received {} frames", got.len());
    assert!(
        recorded
            .lock()
            .unwrap()
            .contains(&InputEvent::MouseMove { x: 9, y: 8 }),
        "runtime input callback missing MouseMove"
    );

    drop(ctrl);
    drop(runtime);
}

/// Regression: the host answer must advertise a reachable interface IP, not
/// loopback, so a controller on another machine can complete ICE.
#[test]
fn host_answer_advertises_configured_interface_ip() {
    // Explicit interface IP (as Kotlin `localIp` / detected iface supplies).
    let ip = HostConfig::default()
        .bind_ip()
        .unwrap_or_else(|| "127.0.0.1".parse().unwrap());
    let (mut ctrl_sig, host_sig) = InProcessSignaling::pair();
    let ctrl_caps = caps_controller();
    let ctrl_thread = thread::spawn(move || {
        TailySession::connect_as_controller_on(
            &ctrl_caps,
            &mut ctrl_sig,
            Some("127.0.0.1".parse().unwrap()),
        )
    });
    let offer = host_sig.recv().expect("offer");
    let (host, answer) =
        TailySession::accept_as_host_on(&caps_host(), &offer, Some(ip)).expect("accept");
    host_sig.send(&answer).expect("answer");
    let ctrl = ctrl_thread.join().expect("join").expect("connect");
    assert!(
        answer
            .lines()
            .any(|l| l.contains("a=candidate:") && l.contains(&ip.to_string())),
        "answer candidate must use {ip}:\n{answer}"
    );
    drop(host);
    drop(ctrl);
}

/// When caps carry no `localIp`, the android engine still selects a
/// non-loopback interface automatically (if-addrs) — unless the host only has
/// loopback, where loopback stays the guarded default.
#[test]
fn engine_auto_detects_non_loopback_bind_ip() {
    let cfg = HostConfig::from_json(r#"{"port":0}"#).unwrap();
    let expected = cfg.bind_ip();
    let engine = Engine::from_config(&cfg, Arc::new(RecordingCallback { events: Arc::new(Mutex::new(Vec::new())) }));
    assert_eq!(engine.bind_ip(), expected);
    if let Some(ip) = expected {
        assert!(!ip.is_loopback(), "auto-detected bind ip must not be loopback: {ip}");
    }
}

fn engine_with_codec(codec: &str) -> Engine {
    let cfg = HostConfig::from_json(&format!(
        r#"{{"codec":"{codec}","localIp":"127.0.0.1","port":0}}"#
    ))
    .unwrap();
    Engine::from_config(&cfg, noop_sink())
}

#[test]
fn offered_video_codecs_parser_and_negotiation_matrix() {
    let sdp_h264 = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\n\
                    m=video 9 UDP/TLS/RTP/SAVPF 127 121\r\na=rtpmap:127 H264/90000\r\n\
                    a=rtpmap:121 rtx/90000\r\n";
    let sdp_h265 = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=rtpmap:102 H265/90000\r\n";
    let sdp_both = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 127 102\r\na=rtpmap:127 H264/90000\r\n\
                    a=rtpmap:102 HEVC/90000\r\n";

    assert_eq!(
        offered_video_codecs(sdp_h264),
        OfferedCodecs { h264: true, h265: false }
    );
    assert_eq!(
        offered_video_codecs(sdp_h265),
        OfferedCodecs { h264: false, h265: true }
    );
    assert_eq!(
        offered_video_codecs(sdp_both),
        OfferedCodecs { h264: true, h265: true }
    );
    // Audio H265/rtx-style lines must not leak into the video set.
    assert_eq!(
        offered_video_codecs("v=0\r\nm=audio 9 RTP/AVP 102\r\na=rtpmap:102 H265/90000\r\n"),
        OfferedCodecs::default()
    );

    let h264 = OfferedCodecs { h264: true, h265: false };
    let h265 = OfferedCodecs { h264: false, h265: true };
    let both = OfferedCodecs { h264: true, h265: true };
    let none = OfferedCodecs::default();
    // Matrix: configured hevc only picks h265 when offered; h264-only offer
    // still gets h264; configured h264 never picks h265; fallback = config.
    assert_eq!(negotiate_codec(Codec::H265, h264), Codec::H264);
    assert_eq!(negotiate_codec(Codec::H265, h265), Codec::H265);
    assert_eq!(negotiate_codec(Codec::H265, both), Codec::H265);
    assert_eq!(negotiate_codec(Codec::H264, h264), Codec::H264);
    assert_eq!(negotiate_codec(Codec::H264, both), Codec::H264);
    assert_eq!(negotiate_codec(Codec::H264, h265), Codec::H264);
    assert_eq!(negotiate_codec(Codec::H265, none), Codec::H265);
    assert_eq!(negotiate_codec(Codec::H264, none), Codec::H264);
}

#[test]
fn h264_only_offer_gets_h264_answer_even_when_configured_hevc() {
    for (configured, offer_codec, expected) in [
        ("hevc", Codec::H264, Codec::H264),
        ("hevc", Codec::H265, Codec::H265),
        ("h264", Codec::H264, Codec::H264),
    ] {
        let mut engine = engine_with_codec(configured);
        let (offer, host_sig, join) = connect_controller_offer(offer_codec);
        let answer = engine.accept_offer(&offer).expect("accept offer");
        assert_eq!(
            engine.negotiated_codec(),
            Some(expected),
            "configured={configured} offer={offer_codec:?}"
        );
        assert_eq!(
            engine.negotiated_codec_name(),
            Some(if expected == Codec::H264 { "h264" } else { "h265" })
        );
        let expected_name = if expected == Codec::H264 { "H264/" } else { "H265/" };
        let other_name = if expected == Codec::H264 { "H265/" } else { "H264/" };
        assert!(
            answer.contains(expected_name),
            "answer must advertise {expected_name}:\n{answer}"
        );
        assert!(
            !answer.contains(other_name),
            "answer must not advertise {other_name}:\n{answer}"
        );
        host_sig.send(&answer).expect("send answer");
        let ctrl = join.join().expect("join").expect("controller connect");
        drop(ctrl);
    }
}

#[test]
fn runtime_status_reports_negotiated_codec_from_offer() {
    let config = HostConfig::from_json(
        r#"{"bind":"127.0.0.1","port":0,"codec":"hevc","localIp":"127.0.0.1"}"#,
    )
    .unwrap();
    let runtime = HostRuntime::start(config, noop_sink()).expect("start runtime");
    let url = format!("http://{}", runtime.local_addr());
    let mut sig = HttpSignaling::new(&url).expect("http signaling");
    let mut ctrl = TailySession::connect_as_controller_on(
        &caps_controller_codec(Codec::H264),
        &mut sig,
        Some("127.0.0.1".parse().unwrap()),
    )
    .expect("connect");
    let answer = ctrl.remote_sdp().expect("answer sdp");
    assert!(answer.contains("H264/"), "answer must advertise H264:\n{answer}");
    assert!(!answer.contains("H265/"), "answer must not advertise H265:\n{answer}");

    let status: serde_json::Value = serde_json::from_str(&runtime.status_json()).unwrap();
    assert_eq!(status["negotiatedCodec"], serde_json::json!("h264"));
    let http_status: serde_json::Value = {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(runtime.local_addr()).expect("connect status");
        s.write_all(b"GET /api/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .expect("write status");
        let mut raw = String::new();
        s.read_to_string(&mut raw).expect("read status");
        let body = raw.split("\r\n\r\n").nth(1).expect("http body");
        serde_json::from_str(body).expect("status json")
    };
    assert_eq!(http_status["negotiatedCodec"], serde_json::json!("h264"));
    drop(ctrl);
    drop(runtime);
}
