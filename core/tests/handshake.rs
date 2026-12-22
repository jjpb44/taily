use taily_core::handshake::{negotiate, Codec, CodecPref, NegotiateError, PeerCaps};
use taily_core::input::{
    ClipboardFile, DpadDir, HostEvent, HostUpdateState, InputEvent,
};

fn pref(codec: Codec) -> CodecPref {
    CodecPref {
        codec,
        profile_id: None,
        packetization_mode: Some(1),
    }
}

fn caps(name: &str, host: bool, controller: bool, codecs: Vec<CodecPref>) -> PeerCaps {
    PeerCaps {
        peer_name: name.into(),
        is_host: host,
        is_controller: controller,
        codecs,
        max_fps: 60,
        max_bitrate_mbps: 20,
        audio: true,
        display_id: 0,
    }
}

fn pref_high() -> Vec<CodecPref> {
    vec![pref(Codec::H265), pref(Codec::H264)]
}

#[test]
fn negotiate_h265_mutual_preference() {
    let local = caps("linux", false, true, pref_high());
    let remote = caps("android-tv", true, false, pref_high());
    let s = negotiate(&local, &remote).unwrap();
    assert_eq!(s.codec.codec, Codec::H265);
    assert!(s.local_controls);
    assert!(!s.local_hosts);
    assert!(s.audio);
    assert_eq!(s.max_fps, 60);
    assert_eq!(s.max_bitrate_mbps, 20);
}

#[test]
fn negotiate_h264_fallback_when_h265_missing() {
    let local = caps("linux", true, true, pref_high());
    let remote = caps("android", true, true, vec![pref(Codec::H264)]);
    let s = negotiate(&local, &remote).unwrap();
    assert_eq!(s.codec.codec, Codec::H264);
    // Both directions allowed.
    assert!(s.local_hosts);
    assert!(s.local_controls);
}

#[test]
fn negotiate_one_side_host_only() {
    let host = caps("host", true, false, vec![pref(Codec::H264)]);
    let ctrl = caps("ctrl", false, true, vec![pref(Codec::H264)]);
    let s_host = negotiate(&host, &ctrl).unwrap();
    assert!(s_host.local_hosts && !s_host.local_controls);
    let s_ctrl = negotiate(&ctrl, &host).unwrap();
    assert!(s_ctrl.local_controls && !s_ctrl.local_hosts);
    assert_eq!(s_host.codec.codec, s_ctrl.codec.codec);
}

#[test]
fn negotiate_both_controller_only_fails() {
    let a = caps("a", false, true, vec![pref(Codec::H264)]);
    let b = caps("b", false, true, vec![pref(Codec::H264)]);
    assert_eq!(negotiate(&a, &b), Err(NegotiateError::NoCompatibleRoles));
}

#[test]
fn negotiate_no_common_codec_fails() {
    let a = caps("a", true, false, vec![pref(Codec::H265)]);
    let b = caps("b", false, true, vec![pref(Codec::H264)]);
    assert_eq!(negotiate(&a, &b), Err(NegotiateError::NoCommonCodec));
}

#[test]
fn negotiate_min_limits_and_audio_intersection() {
    let mut local = caps("linux", true, false, pref_high());
    local.max_fps = 30;
    local.max_bitrate_mbps = 0;
    local.audio = true;
    let mut remote = caps("tv", false, true, pref_high());
    remote.max_fps = 60;
    remote.max_bitrate_mbps = 12;
    remote.audio = false;
    let s = negotiate(&local, &remote).unwrap();
    assert_eq!(s.max_fps, 30);
    assert_eq!(s.max_bitrate_mbps, 12);
    assert!(!s.audio);
}

fn input_roundtrip(ev: InputEvent) {
    let bytes = ev.encode().unwrap();
    let decoded = InputEvent::decode(&bytes).unwrap();
    assert_eq!(decoded, ev);
}

fn host_roundtrip(ev: HostEvent) {
    let bytes = ev.encode().unwrap();
    let decoded = HostEvent::decode(&bytes).unwrap();
    assert_eq!(decoded, ev);
}

#[test]
fn input_roundtrip_all_opcodes() {
    input_roundtrip(InputEvent::MouseMove { x: 65535, y: 1234 });
    input_roundtrip(InputEvent::MouseButton { btn: 2, down: true });
    input_roundtrip(InputEvent::MouseButton { btn: 0, down: false });
    input_roundtrip(InputEvent::Wheel { dx: -1.5, dy: 2.25 });
    input_roundtrip(InputEvent::Key { code: 0x0100_00e1, down: true });
    input_roundtrip(InputEvent::Key { code: 65, down: false });
    input_roundtrip(InputEvent::Text("hello, 世界 🎉".into()));
    input_roundtrip(InputEvent::Magnify { delta: 0.125 });
    for dir in [
        DpadDir::Up,
        DpadDir::Down,
        DpadDir::Left,
        DpadDir::Right,
        DpadDir::Center,
    ] {
        input_roundtrip(InputEvent::DpadDir(dir));
    }
    input_roundtrip(InputEvent::DpadSelect { down: true });
    input_roundtrip(InputEvent::DpadSelect { down: false });
}

#[test]
fn host_roundtrip_all_opcodes() {
    host_roundtrip(HostEvent::CursorEmbedded(true));
    host_roundtrip(HostEvent::CursorEmbedded(false));
    host_roundtrip(HostEvent::CursorShape("default".into()));
    host_roundtrip(HostEvent::ClipboardText("clip – 日本語".into()));
    host_roundtrip(HostEvent::ClipboardFile(vec![
        ClipboardFile {
            size: 0x1_0000_0005,
            token: "tok-1".into(),
            name: "archive.tar.zst".into(),
        },
        ClipboardFile {
            size: 0,
            token: "t2".into(),
            name: "b.txt".into(),
        },
    ]));
    host_roundtrip(HostEvent::SasResult(true));
    host_roundtrip(HostEvent::ClipboardRich);
    host_roundtrip(HostEvent::HostUpdateState {
        state: HostUpdateState::Downloading,
        progress_pct: Some(42),
        available: "1.2.3".into(),
        error: String::new(),
        notes: "notes ✓".into(),
    });
    host_roundtrip(HostEvent::HostUpdateState {
        state: HostUpdateState::Idle,
        progress_pct: None,
        available: String::new(),
        error: String::new(),
        notes: String::new(),
    });
}

#[test]
fn input_wire_layout_matches_upstream() {
    // 0x01: op, mods, x LE, y LE, seq LE (10 bytes).
    let bytes = InputEvent::MouseMove { x: 0x1234, y: 0xabcd }.encode().unwrap();
    assert_eq!(bytes, [0x01, 0, 0x34, 0x12, 0xcd, 0xab, 0, 0, 0, 0]);
    // 0x02/03: op, mods, button, x LE, y LE, seq LE (11 bytes).
    let bytes = InputEvent::MouseButton { btn: 2, down: false }.encode().unwrap();
    assert_eq!(bytes, [0x03, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
    // 0x04: op, mods, flags, x, y, dx f32 LE, dy f32 LE (15 bytes).
    let bytes = InputEvent::Wheel { dx: 1.0, dy: -2.0 }.encode().unwrap();
    assert_eq!(&bytes[..7], &[0x04, 0, 1, 0, 0, 0, 0]);
    assert_eq!(bytes[7..11], 1.0f32.to_le_bytes());
    assert_eq!(bytes[11..15], (-2.0f32).to_le_bytes());
    // 0x07: op, len u16 LE, utf8.
    let bytes = InputEvent::Text("é".into()).encode().unwrap();
    assert_eq!(bytes, [0x07, 2, 0, 0xc3, 0xa9]);
    // 0x10/0x11/0x14/0x15 mirror upstream.
    assert_eq!(HostEvent::CursorEmbedded(true).encode().unwrap(), [0x10, 1]);
    assert_eq!(
        HostEvent::CursorShape("x".into()).encode().unwrap(),
        [0x11, 1, b'x']
    );
    assert_eq!(HostEvent::SasResult(false).encode().unwrap(), [0x14, 0]);
    assert_eq!(HostEvent::ClipboardRich.encode().unwrap(), [0x15]);
    // 0x12: op, flags, tlen u32 LE, utf8.
    assert_eq!(
        HostEvent::ClipboardText("hi".into()).encode().unwrap(),
        [0x12, 0, 2, 0, 0, 0, b'h', b'i']
    );
    // 0x20/0x21 extension opcodes.
    assert_eq!(InputEvent::DpadDir(DpadDir::Left).encode().unwrap(), [0x20, 2]);
    assert_eq!(
        InputEvent::DpadSelect { down: true }.encode().unwrap(),
        [0x21, 1]
    );
}

#[test]
fn decode_rejects_bad_input() {
    assert!(InputEvent::decode(&[]).is_err());
    assert!(InputEvent::decode(&[0x7f]).is_err());
    assert!(InputEvent::decode(&[0x01, 0, 1, 2]).is_err());
    assert!(InputEvent::decode(&[0x07, 1, 0, 0xff]).is_err());
    assert!(HostEvent::decode(&[0x16, 0]).is_err());
}

#[test]
fn handshake_caps_serde_roundtrip() {
    let c = caps("linux", true, true, pref_high());
    let json = serde_json::to_string(&c).unwrap();
    let back: PeerCaps = serde_json::from_str(&json).unwrap();
    assert_eq!(back, c);
}
