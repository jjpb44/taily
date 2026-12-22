//! Sans-JNI host engine: owns str0m host session(s) and forwards input events.
//!
//! Kept free of JNI/Android types so it can be driven from plain `cargo test`
//! with `InProcessSignaling` (see `tests/host_flow.rs`).

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use taily_core::str0m::media::MediaTime;

use taily_core::handshake::{Codec, SessionCaps};
use taily_core::input::InputEvent;
use taily_core::session::{Host, TailySession, INPUT_CHANNEL};

use crate::config::HostConfig;

/// Video codecs detected in a controller offer SDP (`m=video` rtpmap lines).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OfferedCodecs {
    pub h264: bool,
    pub h265: bool,
}

/// Extract offered video codecs from an SDP offer (simple line parser, scoped
/// to the `m=video` section; RTX lines and other codecs are ignored).
pub fn offered_video_codecs(sdp: &str) -> OfferedCodecs {
    let mut offered = OfferedCodecs::default();
    let mut in_video = false;
    for line in sdp.lines() {
        let line = line.trim();
        if line.starts_with("m=") {
            in_video = line.starts_with("m=video ");
            continue;
        }
        if !in_video {
            continue;
        }
        let Some(rest) = line.strip_prefix("a=rtpmap:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let _pt = parts.next();
        let Some(name) = parts.next().and_then(|c| c.split('/').next()) else {
            continue;
        };
        match name.to_ascii_uppercase().as_str() {
            "H264" => offered.h264 = true,
            "H265" | "HEVC" => offered.h265 = true,
            _ => {}
        }
    }
    offered
}

/// Pick the session video codec: phone-configured H265 wins when the offer
/// also has H265; otherwise any offered H264 is used; otherwise fall back to
/// the phone configuration (answer as-is; downstream may fail).
pub fn negotiate_codec(configured: Codec, offered: OfferedCodecs) -> Codec {
    match configured {
        Codec::H265 if offered.h265 => Codec::H265,
        _ if offered.h264 => Codec::H264,
        _ => configured,
    }
}

/// Sink for decoded controller input events.
///
/// Production impl (JNI) calls back into Kotlin `TailyHost.nativeOnInput`;
/// tests record into a `Vec`.
pub trait InputCallback: Send + Sync {
    fn on_input(&self, event: &InputEvent);
}

/// Input events handled by the Kotlin AccessibilityService
/// (`TailyHost.nativeNoteInputApplied`), for `/api/status` E2E assertions.
static INPUT_APPLIED: AtomicU64 = AtomicU64::new(0);

/// Record that Kotlin's AccessibilityService handled one input event.
pub fn note_input_applied() {
    INPUT_APPLIED.fetch_add(1, Ordering::Relaxed);
}

/// Count of input events handled by Kotlin's AccessibilityService.
pub fn input_applied() -> u64 {
    INPUT_APPLIED.load(Ordering::Relaxed)
}

struct SessionSlot {
    host: Host,
    rtp_ts: u64,
}

pub struct Engine {
    caps: SessionCaps,
    /// UDP bind IP for new host sessions; `None` binds `0.0.0.0` (any interface).
    bind_ip: Option<IpAddr>,
    sink: Arc<dyn InputCallback>,
    sessions: Vec<SessionSlot>,
    rtp_step: u64,
    next_session_id: u64,
    raw_frames: u64,
    encoded_frames: u64,
    video_frames: u64,
    input_events: Arc<AtomicU64>,
    keyframe_requested: bool,
    negotiated_codec: Option<Codec>,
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
            video_frames: 0,
            input_events: Arc::new(AtomicU64::new(0)),
            keyframe_requested: false,
            negotiated_codec: None,
        }
    }

    pub fn from_config(config: &HostConfig, sink: Arc<dyn InputCallback>) -> Self {
        Self::new_with_bind_ip(config.to_session_caps(), config.bind_ip(), sink)
    }

    /// UDP IP new host sessions bind to (`None` = `0.0.0.0`, any interface).
    pub fn bind_ip(&self) -> Option<IpAddr> {
        self.bind_ip
    }

    pub fn caps(&self) -> &SessionCaps {
        &self.caps
    }

    /// Accept a controller SDP offer and return the answer SDP.
    ///
    /// The negotiated video codec is offer-driven: phone-configured H265 when
    /// the offer has H265, else offered H264, else the phone config fallback.
    /// The answer SDP is built from per-session caps holding that codec, so it
    /// advertises only the codec the controller can decode.
    pub fn accept_offer(&mut self, offer_sdp: &str) -> Result<String, String> {
        let offered = offered_video_codecs(offer_sdp);
        let negotiated = negotiate_codec(self.caps.codec.codec, offered);
        let mut session_caps = self.caps.clone();
        session_caps.codec.codec = negotiated;
        session_caps.codec.packetization_mode = if negotiated == Codec::H264 { Some(1) } else { None };
        let (mut host, answer) =
            TailySession::accept_as_host_on(&session_caps, offer_sdp, self.bind_ip)
                .map_err(|e| e.to_string())?;
        let sink = self.sink.clone();
        let input_events = self.input_events.clone();
        host.on_input_event(move |ev| {
            input_events.fetch_add(1, Ordering::Relaxed);
            sink.on_input(&ev);
        });
        self.negotiated_codec = Some(negotiated);
        self.sessions.push(SessionSlot { host, rtp_ts: 0 });
        Ok(answer)
    }

    /// Video codec negotiated with the most recent controller offer, if any.
    pub fn negotiated_codec(&self) -> Option<Codec> {
        self.negotiated_codec
    }

    /// `"h264"` / `"h265"` for the negotiated codec, or `None` before any offer.
    pub fn negotiated_codec_name(&self) -> Option<&'static str> {
        self.negotiated_codec.map(codec_name)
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
        self.video_frames = self.video_frames.wrapping_add(written as u64);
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

    /// Encoded access units successfully written to at least one RTP session.
    pub fn video_frames(&self) -> u64 {
        self.video_frames
    }

    /// Input events received from controllers and delivered to Kotlin.
    pub fn input_events(&self) -> u64 {
        self.input_events.load(Ordering::Relaxed)
    }

    /// Input events handled by Kotlin's AccessibilityService (process-wide).
    pub fn input_applied(&self) -> u64 {
        input_applied()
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

fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "h264",
        Codec::H265 => "h265",
    }
}
