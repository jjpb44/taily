//! SDP signaling transports.
//!
//! The trait is deliberately synchronous: str0m is sans-I/O and Taily core has
//! no async runtime, so the transport blocks only for the one offer/answer
//! exchange and callers can drive the media plane with [`crate::session`]'s
//! poll/handle loop.
//!
//! [`HttpSignaling`] is a minimal std-only HTTP/1.1 client (`TcpStream`, no
//! reqwest/hyper/TLS crate). **TLS is terminated at the edge**: signaling is
//! expected over LAN plain HTTP or via `tailscale serve` (which terminates
//! TLS and proxies to the host's plain port, matching upstream TailRemote's
//! deployment model). Passing an `https://` URL returns
//! [`SignalingError::TlsUnsupported`]; put Tailscale/Caddy/any external tunnel
//! in front and give the `http://` URL instead.

use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::http_server::find_header_end;

#[derive(Debug, Error)]
pub enum SignalingError {
    #[error("http signaling failed: {0}")]
    Http(String),
    #[error(
        "TLS is not supported in-process; terminate TLS at the edge \
         (tailscale serve / Caddy / tunnel) and pass its http:// URL"
    )]
    TlsUnsupported,
    #[error("signaling peer disconnected")]
    Closed,
    #[error("invalid signaling response: {0}")]
    Response(String),
}

/// Exchanges one local SDP document for the remote SDP document.
///
/// For a controller the input is an offer and the result is an answer; a
/// host-side transport may be used symmetrically.
pub trait SignalingTransport {
    fn exchange(&mut self, local_sdp: &str) -> Result<String, SignalingError>;

    /// Best-effort IP of the remote signaling peer, used to choose a reachable
    /// local ICE candidate. `None` lets the session fall back to route probing.
    fn remote_ip(&self) -> Option<IpAddr> {
        None
    }
}

/// Client-side HTTP signaling compatible with upstream TailRemote.
///
/// `POST <base>/api/offer` with `{"sdp": "<offer>"}`, expecting
/// `{"sessionID": "...", "sdp": "<answer>"}`. Plain HTTP/1.1 over std
/// `TcpStream`; see the module docs for TLS-at-the-edge.
pub struct HttpSignaling {
    endpoint: Endpoint,
    session_id: Option<String>,
}

struct Endpoint {
    host_header: String,
    connect_host: String,
    port: u16,
    path: String,
}

fn parse_url(base_url: &str) -> Result<Endpoint, SignalingError> {
    let trimmed = base_url.trim();
    if trimmed.starts_with("https://") {
        return Err(SignalingError::TlsUnsupported);
    }
    let rest = if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else if trimmed.contains("://") {
        return Err(SignalingError::Http(format!(
            "unsupported signaling URL scheme: {base_url}"
        )));
    } else {
        trimmed
    };
    let (authority, raw_path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(SignalingError::Http(format!("missing host in `{base_url}`")));
    }
    let (connect_host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (host, tail) = after_bracket
            .split_once(']')
            .ok_or_else(|| SignalingError::Http(format!("bad IPv6 host in `{base_url}`")))?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p
                .parse::<u16>()
                .map_err(|_| SignalingError::Http(format!("bad port in `{base_url}`")))?,
            None => 80,
        };
        (host.to_string(), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        let port = port
            .parse::<u16>()
            .map_err(|_| SignalingError::Http(format!("bad port in `{base_url}`")))?;
        (host.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    let path = if raw_path.is_empty() || raw_path == "/" {
        "/api/offer".to_string()
    } else if raw_path.ends_with("/api/offer") {
        raw_path
    } else {
        format!("{}/api/offer", raw_path.trim_end_matches('/'))
    };
    Ok(Endpoint {
        host_header: authority.to_string(),
        connect_host,
        port,
        path,
    })
}

impl HttpSignaling {
    /// `base_url` is e.g. `http://host:8443` (or the full `/api/offer` URL).
    /// An `https://` URL fails with [`SignalingError::TlsUnsupported`].
    pub fn new(base_url: &str) -> Result<Self, SignalingError> {
        Ok(Self {
            endpoint: parse_url(base_url)?,
            session_id: None,
        })
    }

    /// Session id returned by the last answer, if the host provided one.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// `GET <base>/api/status` body (plain HTTP). Best-effort diagnostics.
    pub fn status_json(&self) -> Result<String, SignalingError> {
        let path = match self.endpoint.path.strip_suffix("/api/offer") {
            Some(base) => format!("{base}/api/status"),
            None => "/api/status".to_string(),
        };
        let mut stream = TcpStream::connect((self.endpoint.connect_host.as_str(), self.endpoint.port))
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        let timeout = Some(Duration::from_secs(5));
        stream
            .set_read_timeout(timeout)
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        stream
            .set_write_timeout(timeout)
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        let head = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            self.endpoint.host_header
        );
        stream
            .write_all(head.as_bytes())
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        let (status, bytes) = read_response(&mut stream)?;
        if !(200..300).contains(&status) {
            return Err(SignalingError::Response(format!(
                "status endpoint returned HTTP {status}"
            )));
        }
        String::from_utf8(bytes).map_err(|e| SignalingError::Response(e.to_string()))
    }
}

#[derive(Serialize)]
struct OfferRequest<'a> {
    sdp: &'a str,
}

#[derive(Deserialize)]
struct OfferResponse {
    #[serde(rename = "sessionID", default)]
    session_id: Option<String>,
    sdp: String,
}

fn parse_status(head: &str) -> Result<u16, SignalingError> {
    head.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| SignalingError::Response("malformed HTTP status line".into()))
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim())
    })
}

fn read_response(stream: &mut TcpStream) -> Result<(u16, Vec<u8>), SignalingError> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return Err(SignalingError::Response("response headers too large".into()));
        }
        let n = stream
            .read(&mut tmp)
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        if n == 0 {
            return Err(SignalingError::Response(
                "connection closed before response headers".into(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let status = parse_status(&head)?;
    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    let content_length = header_value(&head, "content-length")
        .and_then(|v| v.parse::<usize>().ok());
    if let Some(len) = content_length {
        if len > 16 * 1024 * 1024 {
            return Err(SignalingError::Response("response body too large".into()));
        }
        while body.len() < len {
            let n = stream
                .read(&mut tmp)
                .map_err(|e| SignalingError::Http(e.to_string()))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(len);
    } else {
        stream
            .read_to_end(&mut body)
            .map_err(|e| SignalingError::Http(e.to_string()))?;
    }
    Ok((status, body))
}

impl SignalingTransport for HttpSignaling {
    fn remote_ip(&self) -> Option<IpAddr> {
        if let Ok(ip) = self.endpoint.connect_host.parse::<IpAddr>() {
            return Some(ip);
        }
        (self.endpoint.connect_host.as_str(), self.endpoint.port)
            .to_socket_addrs()
            .ok()?
            .next()
            .map(|a| a.ip())
    }

    fn exchange(&mut self, local_sdp: &str) -> Result<String, SignalingError> {
        let body = serde_json::to_vec(&OfferRequest { sdp: local_sdp })
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        let mut stream = TcpStream::connect((self.endpoint.connect_host.as_str(), self.endpoint.port))
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        let timeout = Some(Duration::from_secs(15));
        stream
            .set_read_timeout(timeout)
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        stream
            .set_write_timeout(timeout)
            .map_err(|e| SignalingError::Http(e.to_string()))?;
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.endpoint.path,
            self.endpoint.host_header,
            body.len()
        );
        stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(&body))
            .and_then(|_| stream.flush())
            .map_err(|e| SignalingError::Http(e.to_string()))?;

        let (status, bytes) = read_response(&mut stream)?;
        if !(200..300).contains(&status) {
            let snippet = String::from_utf8_lossy(&bytes);
            let snippet = snippet.trim();
            return Err(SignalingError::Response(if snippet.is_empty() {
                format!("HTTP {status}")
            } else {
                let short: String = snippet.chars().take(200).collect();
                format!("HTTP {status}: {short}")
            }));
        }
        let parsed: OfferResponse = serde_json::from_slice(&bytes)
            .map_err(|e| SignalingError::Response(e.to_string()))?;
        self.session_id = parsed.session_id;
        Ok(parsed.sdp)
    }
}

/// In-process signaling pair for tests and same-process peers.
///
/// Each side's [`exchange`](SignalingTransport::exchange) sends on its own
/// channel and receives the reply on the peer's. [`recv`](Self::recv) and
/// [`send`](Self::send) allow a host to answer an accepted offer directly.
pub struct InProcessSignaling {
    tx: Sender<String>,
    rx: Receiver<String>,
}

impl InProcessSignaling {
    /// Returns `(a, b)`: what `a` sends, `b` receives, and vice versa.
    pub fn pair() -> (Self, Self) {
        let (a_tx, b_rx) = mpsc::channel();
        let (b_tx, a_rx) = mpsc::channel();
        (
            Self { tx: a_tx, rx: a_rx },
            Self { tx: b_tx, rx: b_rx },
        )
    }

    pub fn send(&self, sdp: &str) -> Result<(), SignalingError> {
        self.tx
            .send(sdp.to_string())
            .map_err(|_| SignalingError::Closed)
    }

    pub fn recv(&self) -> Result<String, SignalingError> {
        self.rx.recv().map_err(|_| SignalingError::Closed)
    }
}

impl SignalingTransport for InProcessSignaling {
    fn exchange(&mut self, local_sdp: &str) -> Result<String, SignalingError> {
        self.send(local_sdp)?;
        self.recv()
    }
}
