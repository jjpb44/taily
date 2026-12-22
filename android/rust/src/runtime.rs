//! Engine + HTTP signalling server + driver thread.
//!
//! Mirrors the Linux `taily-hostd` wiring: `POST /api/offer` accepts a
//! controller offer via the shared `taily_core::http_server`, the returned
//! `Host` lives in [`Engine`], and a background thread pumps UDP/str0m.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use taily_core::http_server::{HttpServer, OfferHandler, OfferReply, ServerHandle, ServerState};

use crate::config::HostConfig;
use crate::engine::{Engine, InputCallback};

pub struct HostRuntime {
    addr: SocketAddr,
    engine: Arc<Mutex<Engine>>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    server: Option<ServerHandle>,
    config: HostConfig,
}

impl HostRuntime {
    pub fn start(config: HostConfig, sink: Arc<dyn InputCallback>) -> Result<Self, String> {
        let engine = Arc::new(Mutex::new(Engine::from_config(&config, sink)));

        let offer_handler: OfferHandler = {
            let engine = engine.clone();
            Arc::new(move |sdp: &str| -> Result<OfferReply, String> {
                let mut e = engine
                    .lock()
                    .map_err(|_| "engine mutex poisoned".to_string())?;
                let answer = e.accept_offer(sdp)?;
                let id = e.next_session_id();
                Ok(OfferReply {
                    session_id: format!("taily-{id}"),
                    sdp: answer,
                })
            })
        };

        let state = Arc::new(ServerState::new(config.token.clone(), offer_handler));
        let listen = format!("{}:{}", config.bind, config.port);
        let server = HttpServer::bind(&listen, state).map_err(|e| format!("bind {listen}: {e}"))?;
        let addr = server
            .local_addr()
            .map_err(|e| format!("local_addr: {e}"))?;
        let server_handle = server.spawn();

        let shutdown = Arc::new(AtomicBool::new(false));
        let sd = shutdown.clone();
        let eng = engine.clone();
        let join = thread::spawn(move || {
            while !sd.load(Ordering::SeqCst) {
                if let Ok(mut e) = eng.lock() {
                    e.pump(Duration::from_millis(2));
                }
            }
        });

        Ok(Self {
            addr,
            engine,
            shutdown,
            join: Some(join),
            server: Some(server_handle),
            config,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    pub fn engine(&self) -> Arc<Mutex<Engine>> {
        self.engine.clone()
    }

    pub fn push_encoded(&self, nals: &[u8], keyframe: bool) -> Result<usize, String> {
        let mut e = self
            .engine
            .lock()
            .map_err(|_| "engine mutex poisoned".to_string())?;
        e.push_encoded(nals, keyframe)
    }

    pub fn push_frame_bgra(
        &self,
        buffer: &[u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<u64, String> {
        let mut e = self
            .engine
            .lock()
            .map_err(|_| "engine mutex poisoned".to_string())?;
        e.push_frame_bgra(buffer, width, height, stride)
    }

    pub fn take_keyframe_request(&self) -> bool {
        self.engine
            .lock()
            .map(|mut e| e.take_keyframe_request())
            .unwrap_or(false)
    }

    pub fn status_json(&self) -> String {
        match self.engine.lock() {
            Ok(e) => serde_json::json!({
                "ok": true,
                "addr": self.addr.to_string(),
                "sessions": e.session_count(),
                "connected": e.connected_sessions(),
                "rawFrames": e.raw_frames(),
                "encodedFrames": e.encoded_frames(),
                "codec": self.config.codec,
                "auth": !self.config.token.is_empty(),
            })
            .to_string(),
            Err(_) => serde_json::json!({"ok": false, "error": "engine poisoned"}).to_string(),
        }
    }

    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(server) = self.server.take() {
            server.stop();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        if let Ok(mut e) = self.engine.lock() {
            e.clear();
        }
    }
}

impl Drop for HostRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}
