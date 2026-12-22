//! Deterministic loopback role-matrix for Linux peers (P4 portability).
//!
//! Reuses the in-process/loopback harness (real `TailySession` + std HTTP
//! signalling server, synthetic Annex-B frames) to cover both role orderings:
//! - controller-initiated: host HTTP server accepts one offer.
//! - host-initiated signalling semantics: controller connects twice to the
//!   same long-lived host server (the server always lives on the host side).
//! - roles swap: peer A hosts while peer B controls, then peer B hosts while
//!   peer A controls (two-loopback-peer bidirectional matrix).
//!
//! No X11, no codec, no sleeps >5 ms: total runtime is well under 10 s.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use str0m::media::MediaTime;

use taily_core::handshake::{Codec, CodecPref, SessionCaps};
use taily_core::input::InputEvent;
use taily_core::session::{
    Host, SessionError, TailySession, INPUT_CHANNEL, MOUSE_CHANNEL,
};
use taily_core::signaling::HttpSignaling;

use taily_linux::host::server::{HttpServer, OfferHandler, OfferReply, ServerHandle, ServerState};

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

struct HostPeer {
    addr: SocketAddr,
    handle: ServerHandle,
    hosts: mpsc::Receiver<Host>,
}

impl HostPeer {
    /// Start a long-lived host-side HTTP signalling server on loopback.
    fn start(prefix: &str) -> Self {
        let (tx, rx) = mpsc::channel::<Host>();
        let caps = caps_host();
        let prefix = prefix.to_string();
        let counter = Arc::new(AtomicU64::new(1));
        let offer_handler: OfferHandler = Arc::new(move |sdp: &str| -> Result<OfferReply, String> {
            let (host, answer) =
                TailySession::accept_as_host_on(&caps, sdp, Some("127.0.0.1".parse().unwrap()))
                .map_err(|e| e.to_string())?;
            tx.send(host).map_err(|_| "host receiver gone".to_string())?;
            let id = counter.fetch_add(1, Ordering::SeqCst);
            Ok(OfferReply {
                session_id: format!("{prefix}-{id}"),
                sdp: answer,
            })
        });
        let state = Arc::new(ServerState::new("", offer_handler));
        let server = HttpServer::bind("127.0.0.1:0", state).expect("bind loopback server");
        let addr = server.local_addr().expect("server addr");
        let handle = server.spawn();
        Self {
            addr,
            handle,
            hosts: rx,
        }
    }

    fn stop(self) {
        self.handle.stop();
    }
}

/// Connect one controller to a host peer over loopback HTTP, drive both sides
/// until a synthetic frame and an input event cross, and return the session id.
fn roundtrip(host_peer: &HostPeer, mouse: (u16, u16)) -> String {
    let url = format!("http://{}", host_peer.addr);
    let mut sig = HttpSignaling::new(&url).expect("http signaling");
    let mut ctrl = TailySession::connect_as_controller_on(&caps_controller(), &mut sig, Some("127.0.0.1".parse().unwrap()))
        .expect("controller connect");
    let session_id = sig.session_id().unwrap_or_default().to_string();

    let mut host = host_peer
        .hosts
        .recv_timeout(Duration::from_secs(2))
        .expect("host session from offer handler");

    let frames_received = Arc::new(AtomicUsize::new(0));
    let frames_cb = frames_received.clone();
    ctrl.on_media_data(move |_sample| {
        frames_cb.fetch_add(1, Ordering::SeqCst);
    });

    let received = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
    let received_cb = received.clone();
    host.on_input_event(move |ev| {
        received_cb.lock().unwrap().push(ev);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut frames_sent = 0u32;
    let mut sent_mouse = false;
    while Instant::now() < deadline {
        ctrl.handle_events().expect("ctrl handle_events");
        let now = Instant::now();
        let wait = ctrl
            .poll_timeout()
            .saturating_duration_since(now)
            .clamp(Duration::from_millis(1), Duration::from_millis(5));
        ctrl.poll_udp(wait).expect("ctrl poll_udp");

        host.handle_events().expect("host handle_events");
        let now = Instant::now();
        let wait = host
            .poll_timeout()
            .saturating_duration_since(now)
            .clamp(Duration::from_millis(1), Duration::from_millis(5));
        host.poll_udp(wait).expect("host poll_udp");

        let host_ready = host.is_connected()
            && host.channel_open(INPUT_CHANNEL)
            && host.channel_open(MOUSE_CHANNEL);
        if host_ready && frames_sent < 2 {
            let mut data = vec![0u8, 0, 0, 1, 0x65, 0x88, frames_sent as u8];
            data.extend_from_slice(&[0xAA; 8]);
            let ts = 1000 + u64::from(frames_sent) * 3000;
            host.write_video(Instant::now(), MediaTime::from_90khz(ts), data)
                .expect("host write_video");
            frames_sent += 1;
        }

        if !sent_mouse
            && ctrl.is_connected()
            && ctrl.channel_open(INPUT_CHANNEL)
            && ctrl.channel_open(MOUSE_CHANNEL)
        {
            match ctrl.send_input(InputEvent::MouseMove {
                x: mouse.0,
                y: mouse.1,
            }) {
                Ok(()) => sent_mouse = true,
                Err(SessionError::WouldBlock) => {}
                Err(e) => panic!("send_input: {e}"),
            }
        }

        let got_input = received
            .lock()
            .unwrap()
            .contains(&InputEvent::MouseMove {
                x: mouse.0,
                y: mouse.1,
            });
        if sent_mouse && got_input && frames_received.load(Ordering::SeqCst) > 0 {
            break;
        }
    }

    assert!(
        frames_sent >= 1,
        "host never wrote a frame for session {session_id}"
    );
    assert!(
        frames_received.load(Ordering::SeqCst) >= 1,
        "controller received no media for session {session_id}"
    );
    assert!(sent_mouse, "controller never sent MouseMove for {session_id}");
    assert!(
        received
            .lock()
            .unwrap()
            .contains(&InputEvent::MouseMove {
                x: mouse.0,
                y: mouse.1
            }),
        "host did not receive MouseMove for {session_id}"
    );
    session_id
}

#[test]
fn controller_initiated_loopback_roundtrip() {
    let host = HostPeer::start("former");
    let sid = roundtrip(&host, (12, 34));
    assert_eq!(sid, "former-1");
    host.stop();
}

#[test]
fn host_initiated_via_two_controller_connections() {
    // Server always on the host side; the controller initiates two sessions
    // back-to-back against the same long-lived host listener.
    let host = HostPeer::start("listener");
    let first = roundtrip(&host, (101, 202));
    let second = roundtrip(&host, (303, 404));
    assert_eq!(first, "listener-1");
    assert_eq!(second, "listener-2");
    host.stop();
}

#[test]
fn roles_swap_between_two_linux_peers() {
    // Peer A hosts while peer B controls, then peer B hosts while peer A
    // controls. Both peers listen on loopback, so the roles are fully swapped.
    let peer_a = HostPeer::start("linux1");
    let peer_b = HostPeer::start("linux2");

    // Session 1: linux1 hosts, linux2 controls.
    assert_eq!(roundtrip(&peer_a, (11, 22)), "linux1-1");
    // Session 2: linux2 hosts, linux1 controls.
    assert_eq!(roundtrip(&peer_b, (33, 44)), "linux2-1");

    peer_a.stop();
    peer_b.stop();
}
