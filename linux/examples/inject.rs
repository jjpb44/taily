//! E2E helper: connect as controller, wait for the session, send a click at
//! screen center, keep pumping long enough for the events to be flushed.
//!
//!   cargo run -p taily-linux --example inject -- http://127.0.0.1:18080
//!
//! Prints `connected` once the data channel is open and `sent N` at the end.

use std::time::{Duration, Instant};

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::input::InputEvent;
use taily_core::session::{Controller, TailySession, MOUSE_CHANNEL};
use taily_core::signaling::HttpSignaling;

fn pump(ctrl: &mut Controller) {
    let _ = ctrl.handle_events();
    let now = Instant::now();
    let wait = ctrl
        .poll_timeout()
        .saturating_duration_since(now)
        .clamp(Duration::from_millis(1), Duration::from_millis(10));
    let _ = ctrl.poll_udp(wait);
}

fn main() -> Result<(), String> {
    let url = std::env::args()
        .nth(1)
        .ok_or_else(|| "usage: inject <url>".to_string())?;
    let caps = SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: Some(1),
        },
        audio: false,
        max_fps: 30,
        max_bitrate_mbps: 0,
        display_id: 0,
        local_hosts: false,
        local_controls: true,
    };
    let mut sig = HttpSignaling::new(&url).map_err(|e| e.to_string())?;
    let mut ctrl =
        TailySession::connect_as_controller(&caps, &mut sig).map_err(|e| e.to_string())?;

    let deadline = Instant::now() + Duration::from_secs(15);
    while !(ctrl.is_connected() && ctrl.channel_open(MOUSE_CHANNEL)) {
        pump(&mut ctrl);
        if Instant::now() > deadline {
            return Err("session did not connect in 15s".into());
        }
    }
    println!("connected");

    let events = [
        InputEvent::MouseMove { x: 32768, y: 32768 },
        InputEvent::MouseButton { btn: 0, down: true },
        InputEvent::MouseButton { btn: 0, down: false },
        // btn 1 = GLOBAL_ACTION_HOME in AccessibilityInputService (visible screen change).
        InputEvent::MouseButton { btn: 1, down: true },
    ];
    let mut sent = 0;
    for ev in events {
        match ctrl.send_input(ev) {
            Ok(()) => sent += 1,
            Err(e) => return Err(format!("send_input: {e}")),
        }
        for _ in 0..20 {
            pump(&mut ctrl);
        }
    }
    // Let the reliable input channel flush.
    let flush_until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < flush_until {
        pump(&mut ctrl);
    }
    println!("sent {sent}");
    Ok(())
}
