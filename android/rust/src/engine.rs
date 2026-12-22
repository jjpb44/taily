//! Sans-JNI host engine: owns str0m host session(s) and forwards input events.
//!
//! Kept free of JNI/Android types so it can be driven from plain `cargo test`
//! with `InProcessSignaling` (see `tests/host_flow.rs`).

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use taily_core::str0m::media::MediaTime;

use taily_core::handshake::SessionCaps;
use taily_core::input::InputEvent;
use taily_core::session::{Host, TailySession, INPUT_CHANNEL};

use crate::config::HostConfig;

/// Sink for decoded controller input events.
///
/// Production impl (JNI) calls back into Kotlin `TailyHost.nativeOnInput`;
/// tests record into a `Vec`.
pub trait InputCallback: Send + Sync {
    fn on_input(&self, event: &InputEvent);
}

struct SessionSlot {
    host: Host,
    rtp_ts: u64,
}

pub struct Engine {
    caps: SessionCaps,
    /// UDP bind IP for new host sessions; `None` keeps the loopback default.
    bind_ip: Option<IpAddr>,
    sink: Arc<dyn InputCallback>,
    sessions: Vec<SessionSlot>,
    rtp_step: u64,
    next_session_id: u64,
    raw_frames: u64,
    encoded_frames: u64,
    keyframe_requested: bool,
}

impl Engine {
    pub fn new(caps: SessionCaps, sink: Arc<dyn InputCallback>) -> Self {
        Self::new_with_bind_ip(caps, None, sink)
    }

    pub fn new_with_bind_ip(
        caps: SessionCaps,
        bind_ip: Option<IpAddr>,
        sink: Arc<dyn InputCallback>,
    ) -> Self {
        let fps = if caps.max_fps == 0 { 30 } else { caps.max_fps } as u64;
        Self {
            caps,
            bind_ip,
            sink,
            sessions: Vec::new(),
            rtp_step: (90_000 / fps).max(1),
            next_session_id: 1,
            raw_frames: 0,
            encoded_frames: 0,
            keyframe_requested: false,
        }
    }

    pub fn from_config(config: &HostConfig, sink: Arc<dyn InputCallback>) -> Self {
        Self::new_with_bind_ip(config.to_session_caps(), config.bind_ip(), sink)
    }

    /// UDP IP new host sessions bind to (`None` = loopback default).
    pub fn bind_ip(&self) -> Option<IpAddr> {
        self.bind_ip
    }

    pub fn caps(&self) -> &SessionCaps {
        &self.caps
    }

    /// Accept a controller SDP offer and return the answer SDP.
    pub fn accept_offer(&mut self, offer_sdp: &str) -> Result<String, String> {
        let (mut host, answer) = TailySession::accept_as_host_on(&self.caps, offer_sdp, self.bind_ip)
            .map_err(|e| e.to_string())?;
        let sink = self.sink.clone();
        host.on_input_event(move |ev| sink.on_input(&ev));
        self.sessions.push(SessionSlot { host, rtp_ts: 0 });
        Ok(answer)
    }

    pub fn next_session_id(&mut self) -> u64 {
        let id = self.next_session_id;
        self.next_session_id += 1;
        id
    }

    /// Push one encoded Annex-B access unit (HEVC/H.264, from MediaCodec) to
    /// every connected session. Returns how many sessions were written.
    pub fn push_encoded(&mut self, nals: &[u8], _keyframe: bool) -> Result<usize, String> {
        self.encoded_frames += 1;
        let mut written = 0usize;
        for slot in self.sessions.iter_mut() {
            if slot.host.is_connected() && slot.host.channel_open(INPUT_CHANNEL) {
                let mt = MediaTime::from_90khz(slot.rtp_ts);
                slot.host
                    .write_video(Instant::now(), mt, nals.to_vec())
                    .map_err(|e| e.to_string())?;
                slot.rtp_ts = slot.rtp_ts.wrapping_add(self.rtp_step);
                written += 1;
            }
        }
        Ok(written)
    }

    /// Raw RGBA_8888/BGRA frame from MediaProjection (`nativePushFrame`).
    ///
    /// Encoding happens in Kotlin (MediaCodec), so the Rust core only
    /// validates the buffer and keeps counters. Returns the raw frame count.
    pub fn push_frame_bgra(
        &mut self,
        buffer: &[u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<u64, String> {
        if width == 0 || height == 0 {
            return Err("frame dimensions must be non-zero".into());
        }
        let min_stride = width.checked_mul(4).ok_or("width overflow")?;
        if stride < min_stride {
            return Err(format!("stride {stride} smaller than width*4 ({min_stride})"));
        }
        let needed = (stride as usize)
            .checked_mul(height as usize)
            .ok_or("frame size overflow")?;
        if buffer.len() < needed {
            return Err(format!(
                "buffer too small: {} < {needed} (stride {stride} x {height})",
                buffer.len()
            ));
        }
        self.raw_frames += 1;
        Ok(self.raw_frames)
    }

    /// Drive events + wait up to `max_wait` for one UDP datagram per session.
    pub fn pump(&mut self, max_wait: Duration) {
        if self.sessions.is_empty() {
            std::thread::sleep(max_wait.min(Duration::from_millis(10)));
            return;
        }
        let cap = max_wait.max(Duration::from_millis(1));
        for slot in self.sessions.iter_mut() {
            let _ = slot.host.handle_events();
            if slot.host.take_keyframe_request() {
                self.keyframe_requested = true;
            }
            let now = Instant::now();
            let wait = slot
                .host
                .poll_timeout()
                .saturating_duration_since(now)
                .clamp(Duration::from_millis(1), cap);
            if slot.host.poll_udp(wait).is_err() {
                // A bad datagram must not kill the host loop.
                continue;
            }
        }
    }

    /// True if the remote controller asked for a keyframe since last call.
    pub fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.keyframe_requested)
    }

    pub fn raw_frames(&self) -> u64 {
        self.raw_frames
    }

    pub fn encoded_frames(&self) -> u64 {
        self.encoded_frames
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn connected_sessions(&self) -> usize {
        self.sessions.iter().filter(|s| s.host.is_connected()).count()
    }

    pub fn clear(&mut self) {
        self.sessions.clear();
    }
}
