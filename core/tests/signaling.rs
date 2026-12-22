//! Std-only HTTP signaling client tests against the real in-crate HTTP server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use taily_core::http_server::{HttpServer, OfferHandler, OfferReply, ServerState};
use taily_core::signaling::{HttpSignaling, SignalingError, SignalingTransport};

fn server() -> (std::net::SocketAddr, taily_core::http_server::ServerHandle) {
    let handler: OfferHandler = Arc::new(|sdp: &str| -> Result<OfferReply, String> {
        if sdp.starts_with("v=0") {
            Ok(OfferReply {
                session_id: "sess-42".into(),
                sdp: format!("v=0\r\nanswer-to-{sdp}"),
            })
        } else {
            Err("invalid sdp: missing v=0".into())
        }
    });
    let state = Arc::new(ServerState::new("", handler));
    let srv = HttpServer::bind("127.0.0.1:0", state).expect("bind");
    let addr = srv.local_addr().expect("addr");
    (addr, srv.spawn())
}

#[test]
fn https_url_reports_tls_unsupported() {
    let err = match HttpSignaling::new("https://box.tailnet.ts.net") {
        Ok(_) => panic!("expected TlsUnsupported"),
        Err(e) => e,
    };
    assert!(matches!(err, SignalingError::TlsUnsupported));
    let msg = err.to_string().to_lowercase();
    assert!(msg.contains("tailscale") && msg.contains("tls"), "{msg}");
}

#[test]
fn exchange_roundtrip_over_plain_http() {
    let (addr, handle) = server();
    let mut sig = HttpSignaling::new(&format!("http://{addr}")).expect("client");
    let answer = sig.exchange("v=0 offer").expect("exchange");
    assert_eq!(answer, "v=0\r\nanswer-to-v=0 offer");
    assert_eq!(sig.session_id(), Some("sess-42"));
    handle.stop();
}

#[test]
fn full_api_offer_url_is_accepted() {
    let (addr, handle) = server();
    let mut sig =
        HttpSignaling::new(&format!("http://{addr}/api/offer")).expect("client");
    let answer = sig.exchange("v=0 offer").expect("exchange");
    assert!(answer.starts_with("v=0"));
    handle.stop();
}

#[test]
fn non_2xx_is_structured_error() {
    let (addr, handle) = server();
    let mut sig = HttpSignaling::new(&format!("http://{addr}")).expect("client");
    let err = sig.exchange("garbage").expect_err("422");
    match err {
        SignalingError::Response(msg) => assert!(msg.contains("422"), "{msg}"),
        other => panic!("expected Response error, got {other:?}"),
    }
    // Client stays usable after an error response.
    assert!(sig.exchange("v=0 offer").is_ok());
    handle.stop();
}

#[test]
fn malformed_http_response_is_error_not_panic() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let t = thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"NOT-HTTP\r\n\r\n");
        }
    });
    let mut sig = HttpSignaling::new(&format!("http://{addr}")).unwrap();
    let err = sig.exchange("v=0 offer").unwrap_err();
    assert!(matches!(err, SignalingError::Response(_)), "{err:?}");
    let _ = t.join();
}

#[test]
fn connection_refused_is_http_error() {
    // Bind then drop to get a free port with no listener.
    let addr = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let mut sig = HttpSignaling::new(&format!("http://{addr}")).unwrap();
    let err = sig.exchange("v=0").unwrap_err();
    assert!(matches!(err, SignalingError::Http(_)), "{err:?}");
}
