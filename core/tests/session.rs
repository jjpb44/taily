use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use str0m::channel::Reliability;

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::input::{HostEvent, InputEvent};
use taily_core::session::{
    Controller, Host, SessionError, TailySession, INPUT_CHANNEL, MOUSE_CHANNEL,
};
use taily_core::signaling::{InProcessSignaling, SignalingTransport};

fn loopback() -> Option<IpAddr> {
    Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
}

fn caps(audio: bool) -> SessionCaps {
    SessionCaps {
        codec: CodecPref {
            codec: Codec::H264,
            profile_id: None,
            packetization_mode: None,
        },
        audio,
        max_fps: 60,
        max_bitrate_mbps: 20,
        display_id: 0,
        local_hosts: false,
        local_controls: true,
    }
}

fn drive_once<F: FnMut(&mut Controller)>(ctrl: &mut Controller, mut f: F) -> Result<(), SessionError> {
    ctrl.handle_events()?;
    let now = Instant::now();
    let wait = ctrl
        .poll_timeout()
        .saturating_duration_since(now)
        .max(Duration::from_millis(1));
    ctrl.poll_udp(wait)?;
    f(ctrl);
    Ok(())
}

fn drive_host_once(host: &mut Host) -> Result<(), SessionError> {
    host.handle_events()?;
    let now = Instant::now();
    let wait = host
        .poll_timeout()
        .saturating_duration_since(now)
        .max(Duration::from_millis(1));
    host.poll_udp(wait).map(|_| ())
}

#[test]
fn in_process_mouse_move_roundtrip() {
    let session_caps = caps(true);
    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();
    let received = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
    let done = Arc::new(AtomicBool::new(false));

    let ctrl_caps = session_caps.clone();
    let ctrl_done = done.clone();
    let ctrl_thread = thread::spawn(move || -> Controller {
        let mut ctrl =
            TailySession::connect_as_controller_on(&ctrl_caps, &mut ctrl_sig, loopback())
                .expect("connect");
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut sent = false;
        while Instant::now() < deadline && !ctrl_done.load(Ordering::SeqCst) {
            drive_once(&mut ctrl, |c| {
                if !sent
                    && c.is_connected()
                    && c.channel_open(INPUT_CHANNEL)
                    && c.channel_open(MOUSE_CHANNEL)
                {
                    c.send_input(InputEvent::MouseMove { x: 123, y: 456 })
                        .expect("send mouse move");
                    sent = true;
                }
            })
            .expect("drive controller");
        }
        assert!(sent, "controller never sent the mouse move");
        ctrl
    });

    // Host side signaling on the test thread.
    let offer = host_sig.recv().expect("offer");
    assert!(offer.contains("m=video"), "offer must have video m-line");
    assert!(offer.contains("m=audio"), "offer must have audio m-line");
    let (mut host, answer) =
        TailySession::accept_as_host_on(&session_caps, &offer, loopback())
            .expect("accept offer");
    assert!(answer.contains("m=video"), "answer must have video m-line");
    host_sig.send(&answer).expect("send answer");

    let host_received = received.clone();
    let host_done = done.clone();
    host.on_input_event(move |ev| {
        host_received.lock().unwrap().push(ev);
        host_done.store(true, Ordering::SeqCst);
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let host_thread = thread::spawn(move || -> Host {
        while Instant::now() < deadline && !done.load(Ordering::SeqCst) {
            drive_host_once(&mut host).expect("drive host");
        }
        host
    });

    let mut ctrl = ctrl_thread.join().expect("controller thread");
    let mut host = host_thread.join().expect("host thread");

    let events = received.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![InputEvent::MouseMove { x: 123, y: 456 }],
        "host must decode the MouseMove frame"
    );

    // Verify channel configs on both sides.
    for (label, ordered, reliability) in [
        (INPUT_CHANNEL, true, Reliability::Reliable),
        (
            MOUSE_CHANNEL,
            false,
            Reliability::MaxRetransmits { retransmits: 0 },
        ),
    ] {
        let hc = host.channel_config(label).expect("host channel config");
        assert_eq!(hc.ordered, ordered, "host {label} ordered");
        assert_eq!(hc.reliability, reliability, "host {label} reliability");
        let cc = ctrl.channel_config(label).expect("controller channel config");
        assert_eq!(cc.ordered, ordered, "controller {label} ordered");
        assert_eq!(cc.reliability, reliability, "controller {label} reliability");
    }
}

#[test]
fn in_process_host_event_roundtrip() {
    let session_caps = caps(false);
    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();
    let received = Arc::new(Mutex::new(Vec::<HostEvent>::new()));
    let done = Arc::new(AtomicBool::new(false));

    let ctrl_caps = session_caps.clone();
    let ctrl_received = received.clone();
    let ctrl_done = done.clone();
    let ctrl_thread = thread::spawn(move || -> Controller {
        let mut ctrl =
            TailySession::connect_as_controller_on(&ctrl_caps, &mut ctrl_sig, loopback())
                .expect("connect");
        let received = ctrl_received.clone();
        let done = ctrl_done.clone();
        ctrl.on_host_event(move |ev| {
            received.lock().unwrap().push(ev);
            done.store(true, Ordering::SeqCst);
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && !ctrl_done.load(Ordering::SeqCst) {
            drive_once(&mut ctrl, |_| {}).expect("drive controller");
        }
        ctrl
    });

    let offer = host_sig.recv().expect("offer");
    assert!(!offer.contains("m=audio"), "audio disabled: no audio m-line");
    let (mut host, answer) =
        TailySession::accept_as_host_on(&session_caps, &offer, loopback())
            .expect("accept offer");
    host_sig.send(&answer).expect("send answer");

    let host_done = done.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    let host_thread = thread::spawn(move || -> Host {
        let keep = Instant::now() + Duration::from_secs(15);
        let mut sent = false;
        while Instant::now() < keep {
            host.handle_events().expect("handle events");
            let now = Instant::now();
            let wait = host
                .poll_timeout()
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            host.poll_udp(wait).expect("poll udp");
            if !sent && host.is_connected() && host.channel_open(INPUT_CHANNEL) {
                host.send_host_event(HostEvent::CursorShape("hand".into()))
                    .expect("send host event");
                sent = true;
            }
            if host_done.load(Ordering::SeqCst) || (sent && Instant::now() > deadline) {
                break;
            }
        }
        host
    });

    let _ctrl = ctrl_thread.join().expect("controller thread");
    let _host = host_thread.join().expect("host thread");

    let events = received.lock().unwrap().clone();
    assert_eq!(events, vec![HostEvent::CursorShape("hand".into())]);
}

#[test]
fn in_process_exchange_via_trait() {
    let (mut a, b) = InProcessSignaling::pair();
    let t = thread::spawn(move || {
        let got = b.recv().expect("recv");
        b.send("pong").expect("send");
        got
    });
    let reply = a.exchange("ping").expect("exchange");
    assert_eq!(reply, "pong");
    assert_eq!(t.join().unwrap(), "ping");
}

#[test]
fn default_bind_is_unspecified_all_interfaces() {
    let session_caps = caps(false);
    // Host default bind: socket bound to 0.0.0.0.
    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();
    let ctrl_caps = session_caps.clone();
    let ctrl_thread = thread::spawn(move || {
        TailySession::connect_as_controller_on(&ctrl_caps, &mut ctrl_sig, loopback())
            .expect("connect")
    });
    let offer = host_sig.recv().expect("offer");
    let (host, answer) = TailySession::accept_as_host(&session_caps, &offer).expect("accept offer");
    assert_eq!(
        host.local_addr().expect("host local addr").ip(),
        IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        "host default bind must be 0.0.0.0"
    );
    host_sig.send(&answer).expect("send answer");
    let _ctrl = ctrl_thread.join().expect("controller thread");

    // Controller default bind: socket bound to 0.0.0.0.
    let (host_sig, mut ctrl_sig) = InProcessSignaling::pair();
    let ctrl_caps = caps(false);
    let ctrl_thread = thread::spawn(move || {
        TailySession::connect_as_controller(&ctrl_caps, &mut ctrl_sig).expect("connect")
    });
    let offer = host_sig.recv().expect("offer");
    let (_host, answer) =
        TailySession::accept_as_host_on(&session_caps, &offer, loopback()).expect("accept offer");
    host_sig.send(&answer).expect("send answer");
    let ctrl = ctrl_thread.join().expect("controller thread");
    assert_eq!(
        ctrl.local_addr().expect("controller local addr").ip(),
        IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        "controller default bind must be 0.0.0.0"
    );
}
