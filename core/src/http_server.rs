//! Minimal std-only HTTP/1.1 signalling server shared by all Taily hosts
//! (`taily-hostd` on Linux, `taily-android` on Android).
//!
//! Deliberately no axum/hyper/actix: one `TcpListener`, a thread per
//! connection, `Connection: close`. TLS is terminated externally (Tailscale
//! serve, Caddy) in front of the plain-HTTP port.
//!
//! Endpoints (mirroring upstream semantics):
//! - `POST /api/auth`   `{"token":"..."}` -> `{}` + `Set-Cookie: tr_auth=...`
//! - `POST /api/offer`  `{"sdp":"..."}` -> `{"sessionID":"...","sdp":"..."}`
//! - `GET  /api/status` health/status JSON
//!
//! Auth for `/api/offer` accepts `tr_auth` cookie, `Authorization: Bearer`,
//! `?token=`, or a `token` field in the JSON body. Empty configured token
//! disables auth (dev mode).

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferReply {
    pub session_id: String,
    pub sdp: String,
}

pub type OfferHandler = Arc<dyn Fn(&str) -> Result<OfferReply, String> + Send + Sync>;

pub struct ServerState {
    pub token: String,
    pub offer_handler: OfferHandler,
    pub status_extra: Option<Box<dyn Fn() -> Value + Send + Sync>>,
    pub started: Instant,
}

impl ServerState {
    pub fn new(token: impl Into<String>, offer_handler: OfferHandler) -> Self {
        Self {
            token: token.into(),
            offer_handler,
            status_extra: None,
            started: Instant::now(),
        }
    }

    pub fn with_status_extra(
        mut self,
        f: impl Fn() -> Value + Send + Sync + 'static,
    ) -> Self {
        self.status_extra = Some(Box::new(f));
        self
    }
}

pub struct HttpServer {
    listener: TcpListener,
    state: Arc<ServerState>,
    shutdown: Arc<AtomicBool>,
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl HttpServer {
    pub fn bind(addr: &str, state: Arc<ServerState>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            state,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn bind_addr(addr: SocketAddr, state: Arc<ServerState>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            state,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Spawn the accept loop on a background thread.
    pub fn spawn(self) -> ServerHandle {
        let addr = self.listener.local_addr().expect("listener addr");
        let shutdown = self.shutdown.clone();
        let shutdown_thread = self.shutdown.clone();
        let join = thread::spawn(move || {
            while !shutdown_thread.load(Ordering::SeqCst) {
                match self.listener.accept() {
                    Ok((stream, _peer)) => {
                        let state = self.state.clone();
                        thread::spawn(move || {
                            let _ = handle_connection(stream, &state);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => {
                        eprintln!("http accept error: {e}");
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        });
        ServerHandle {
            addr,
            shutdown,
            join: Some(join),
        }
    }
}

impl ServerHandle {
    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        let raw = self.header("cookie")?;
        for part in raw.split(';') {
            if let Some((k, v)) = part.split_once('=') {
                if k.trim() == name {
                    return Some(v.trim());
                }
            }
        }
        None
    }
}

struct Response {
    status: u16,
    reason: &'static str,
    body: String,
    headers: Vec<(String, String)>,
}

impl Response {
    fn json(status: u16, reason: &'static str, value: Value) -> Self {
        Self {
            status,
            reason,
            body: value.to_string(),
            headers: Vec::new(),
        }
    }

    fn error(status: u16, reason: &'static str, message: impl Into<String>, auth: bool) -> Self {
        let mut v = json!({ "error": message.into() });
        if auth {
            v["authRequired"] = json!(true);
        }
        Self::json(status, reason, v)
    }
}

pub(crate) fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return Err("headers too large".into());
        }
        match stream.read(&mut tmp) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err("eof before end of headers".into());
            }
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) => return Err(format!("read: {e}")),
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().ok_or("empty request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?.to_string();
    let target = parts.next().ok_or("missing target")?;
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let content_length = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > 4 * 1024 * 1024 {
        return Err("body too large".into());
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
            Err(e) => return Err(format!("read body: {e}")),
        }
    }
    body.truncate(content_length);
    Ok(Some(Request {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn const_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn query_token(query: &str) -> Option<&str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" {
                return Some(v);
            }
        }
    }
    None
}

fn authorized(state: &ServerState, req: &Request, body_token: Option<&str>) -> bool {
    if state.token.is_empty() {
        return true;
    }
    if let Some(t) = query_token(&req.query) {
        if const_eq(t, &state.token) {
            return true;
        }
    }
    if let Some(h) = req.header("authorization") {
        let t = h
            .strip_prefix("Bearer ")
            .or_else(|| h.strip_prefix("bearer "));
        if let Some(t) = t {
            if const_eq(t, &state.token) {
                return true;
            }
        }
    }
    if let Some(t) = req.cookie("tr_auth") {
        if const_eq(t, &state.token) {
            return true;
        }
    }
    if let Some(t) = body_token {
        if const_eq(t, &state.token) {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
struct AuthBody {
    #[serde(default)]
    token: Option<String>,
}

#[derive(Deserialize)]
struct OfferBody {
    #[serde(default)]
    sdp: String,
    #[serde(default)]
    token: Option<String>,
}

fn route(state: &ServerState, req: &Request) -> Response {
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/auth") => {
            let parsed: AuthBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Response::error(400, "Bad Request", format!("invalid JSON: {e}"), false)
                }
            };
            let got = parsed.token.unwrap_or_default();
            if !state.token.is_empty() && !const_eq(&got, &state.token) {
                return Response::error(401, "Unauthorized", "Invalid access token.", true);
            }
            let mut resp = Response::json(200, "OK", json!({}));
            if !state.token.is_empty() {
                resp.headers.push((
                    "Set-Cookie".to_string(),
                    format!(
                        "tr_auth={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000",
                        state.token
                    ),
                ));
            }
            resp
        }
        ("POST", "/api/offer") => {
            let parsed: OfferBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Response::error(400, "Bad Request", format!("invalid JSON: {e}"), false)
                }
            };
            if !authorized(state, req, parsed.token.as_deref()) {
                return Response::error(401, "Unauthorized", "Authentication required.", true);
            }
            if parsed.sdp.trim().is_empty() {
                return Response::error(400, "Bad Request", "missing sdp", false);
            }
            match (state.offer_handler)(&parsed.sdp) {
                Ok(reply) => Response::json(
                    200,
                    "OK",
                    json!({ "sessionID": reply.session_id, "sdp": reply.sdp }),
                ),
                Err(e) => Response::error(422, "Unprocessable Entity", e, false),
            }
        }
        ("GET", "/api/status") => {
            let mut body = json!({
                "ok": true,
                "status": "ok",
                "uptimeMs": state.started.elapsed().as_millis() as u64,
            });
            if let Some(extra) = &state.status_extra {
                if let Some(obj) = body.as_object_mut() {
                    if let Some(Value::Object(extra_obj)) = Some(extra()) {
                        for (k, v) in extra_obj {
                            obj.insert(k, v);
                        }
                    }
                }
            }
            Response::json(200, "OK", body)
        }
        _ => Response::error(404, "Not Found", "Endpoint not implemented", false),
    }
}

fn write_response(stream: &mut TcpStream, resp: &Response) -> std::io::Result<()> {
    let body = resp.body.as_bytes();
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status, resp.reason, body.len()
    );
    for (k, v) in &resp.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn handle_connection(mut stream: TcpStream, state: &ServerState) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let req = match read_request(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(()),
        Err(e) => {
            let resp = Response::error(400, "Bad Request", e, false);
            return write_response(&mut stream, &resp);
        }
    };
    let resp = route(state, &req);
    write_response(&mut stream, &resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_http(addr: SocketAddr, req: &str) -> (u16, String, String) {
        let mut s = TcpStream::connect(addr).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).expect("write");
        let mut buf = String::new();
        s.read_to_string(&mut buf).expect("read");
        let (head, body) = buf.split_once("\r\n\r\n").expect("http response split");
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .expect("status code");
        (status, head.to_string(), body.to_string())
    }

    fn post(path: &str, headers: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn test_state() -> Arc<ServerState> {
        let handler: OfferHandler = Arc::new(|sdp: &str| {
            if sdp.starts_with("v=0") {
                Ok(OfferReply {
                    session_id: "sess-1".into(),
                    sdp: "v=0\r\nanswer".into(),
                })
            } else {
                Err("invalid sdp: missing v=0".into())
            }
        });
        Arc::new(ServerState::new("secret-token", handler))
    }

    #[test]
    fn server_roundtrip_auth_offer_status() {
        let server = HttpServer::bind("127.0.0.1:0", test_state()).expect("bind");
        let addr = server.local_addr().unwrap();
        let handle = server.spawn();

        // Status is public health check.
        let (status, _head, body) = raw_http(
            addr,
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["ok"], json!(true));
        assert_eq!(v["status"], json!("ok"));

        // Wrong token -> 401 structured JSON.
        let (status, _h, body) = raw_http(
            addr,
            &post("/api/auth", "", r#"{"token":"nope"}"#),
        );
        assert_eq!(status, 401);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["authRequired"], json!(true));
        assert!(v["error"].as_str().unwrap().contains("token"));

        // Right token -> 200 + Set-Cookie.
        let (status, head, body) = raw_http(
            addr,
            &post("/api/auth", "", r#"{"token":"secret-token"}"#),
        );
        assert_eq!(status, 200);
        assert!(head.to_ascii_lowercase().contains("set-cookie: tr_auth=secret-token"));
        assert_eq!(body, "{}");

        // Offer without auth -> 401.
        let (status, _h, body) = raw_http(
            addr,
            &post("/api/offer", "", r#"{"sdp":"v=0 fake"}"#),
        );
        assert_eq!(status, 401);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["authRequired"], json!(true));

        // Offer with cookie -> 200 {sessionID, sdp}.
        let (status, _h, body) = raw_http(
            addr,
            &post(
                "/api/offer",
                "Cookie: tr_auth=secret-token\r\n",
                r#"{"sdp":"v=0 fake offer"}"#,
            ),
        );
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["sessionID"], json!("sess-1"));
        assert_eq!(v["sdp"], json!("v=0\r\nanswer"));

        // Fake/invalid sdp from handler -> 422 structured error, server alive.
        let (status, _h, body) = raw_http(
            addr,
            &post(
                "/api/offer",
                "Cookie: tr_auth=secret-token\r\n",
                r#"{"sdp":"garbage"}"#,
            ),
        );
        assert_eq!(status, 422);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert!(v["error"].as_str().unwrap().contains("invalid sdp"));

        // Invalid JSON body -> 400.
        let (status, _h, body) = raw_http(
            addr,
            &post("/api/auth", "", "{not json"),
        );
        assert_eq!(status, 400);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert!(v["error"].as_str().unwrap().contains("invalid JSON"));

        // Unknown route -> 404.
        let (status, _h, body) = raw_http(
            addr,
            "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(status, 404);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert!(v["error"].is_string());

        // Server still alive after all of the above.
        let (status, _h, _b) = raw_http(
            addr,
            "GET /api/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(status, 200);

        handle.stop();
    }

    #[test]
    fn empty_config_token_disables_auth() {
        let handler: OfferHandler = Arc::new(|_sdp| {
            Ok(OfferReply {
                session_id: "s".into(),
                sdp: "answer".into(),
            })
        });
        let state = Arc::new(ServerState::new("", handler));
        let server = HttpServer::bind("127.0.0.1:0", state).unwrap();
        let addr = server.local_addr().unwrap();
        let handle = server.spawn();
        let (status, _h, body) =
            raw_http(addr, &post("/api/offer", "", r#"{"sdp":"anything"}"#));
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["sessionID"], json!("s"));
        handle.stop();
    }
}
