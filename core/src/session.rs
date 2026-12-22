//! str0m session glue: offer/answer, media tracks, and data channels.
//!
//! The session is sans-I/O in spirit: [`Controller`] and [`Host`] own a bound
//! UDP socket and expose a poll/handle loop rather than spawning threads:
//!
//! ```
//! # use std::time::Duration;
//! # fn drive(s: &mut taily_core::session::Host) -> Result<(), taily_core::session::SessionError> {
//! loop {
//!     s.handle_events()?;
//!     let now = std::time::Instant::now();
//!     let wait = s.poll_timeout().saturating_duration_since(now).max(Duration::from_millis(1));
//!     s.poll_udp(wait)?;
//! }
//! # }
//! ```
//!
//! Data channels mirror upstream TailRemote: `input` is reliable and ordered,
//! `mouse` is unordered with `maxRetransmits = 0`.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer};
use str0m::channel::{ChannelConfig, ChannelData, ChannelId, Reliability};
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use thiserror::Error;

use crate::handshake::{Codec, SessionCaps};
use crate::input::{HostEvent, InputEvent};
use crate::media::TrackKind;
use crate::signaling::{SignalingError, SignalingTransport};

pub const INPUT_CHANNEL: &str = "input";
pub const MOUSE_CHANNEL: &str = "mouse";

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("signaling: {0}")]
    Signaling(#[from] SignalingError),
    #[error("invalid sdp: {0}")]
    Sdp(String),
    #[error("candidate: {0}")]
    Candidate(String),
    #[error("datagram: {0}")]
    Datagram(String),
    #[error("str0m: {0}")]
    Rtc(#[from] str0m::RtcError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("data channel `{0}` is not open")]
    ChannelNotOpen(&'static str),
    #[error("data channel buffer full")]
    WouldBlock,
    #[error("sdp negotiation produced no offer")]
    NoChanges,
    #[error("no negotiated video media")]
    NoVideoMedia,
}

fn media_kind_for(track: TrackKind) -> MediaKind {
    match track {
        TrackKind::Video(_) => MediaKind::Video,
        TrackKind::Audio => MediaKind::Audio,
    }
}

/// str0m config restricted to the codecs declared by `caps`: the single
/// negotiated video codec (`h264` or `h265`) and, when enabled, Opus audio.
/// Without this str0m advertises every default codec (VP8/VP9/AV1/H264/H265),
/// so the answer would not match the codec the caller actually encodes/decodes.
fn rtc_for(caps: &SessionCaps) -> Rtc {
    let mut config = Rtc::builder();
    {
        let codecs = config.codec_config();
        codecs.clear();
        if caps.audio {
            codecs.enable_opus(true, false);
        }
        match caps.codec.codec {
            Codec::H264 => codecs.enable_h264(true),
            Codec::H265 => codecs.enable_h265(true),
        }
    }
    config.build(Instant::now())
}

fn input_channel_config() -> ChannelConfig {
    ChannelConfig {
        label: INPUT_CHANNEL.to_string(),
        ordered: true,
        reliability: Reliability::Reliable,
        ..Default::default()
    }
}

fn mouse_channel_config() -> ChannelConfig {
    ChannelConfig {
        label: MOUSE_CHANNEL.to_string(),
        ordered: false,
        reliability: Reliability::MaxRetransmits { retransmits: 0 },
        ..Default::default()
    }
}

type HostEventCallback = Box<dyn FnMut(HostEvent) + Send>;
type InputEventCallback = Box<dyn FnMut(InputEvent) + Send>;
type MediaCallback = Box<dyn FnMut(MediaSample) + Send>;

/// One depayloaded video/audio access unit received from the remote peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSample {
    pub mid: Mid,
    pub time: MediaTime,
    /// Codec access unit (for H.264: Annex-B access unit).
    pub data: Arc<[u8]>,
    /// Remote-side keyframe flag (IDR / SPS+PPS present).
    pub keyframe: bool,
}

/// Local interface IP the kernel would use to reach `peer` (route lookup only,
/// no packet sent).
fn local_ip_toward(peer: IpAddr) -> Option<IpAddr> {
    let bind: SocketAddr = if peer.is_ipv4() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    };
    let probe = UdpSocket::bind(bind).ok()?;
    probe.connect(SocketAddr::new(peer, 9)).ok()?;
    let ip = probe.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// Fallback when no peer hint is available: IP used for the default route.
fn default_route_ip() -> Option<IpAddr> {
    local_ip_toward(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)))
}

/// First `a=candidate:` IP in an SDP document (the remote peer's address).
fn first_candidate_ip(sdp: &str) -> Option<IpAddr> {
    for line in sdp.lines() {
        let Some(rest) = line.trim().strip_prefix("a=candidate:") else {
            continue;
        };
        // foundation component transport priority ip port typ ...
        let ip = rest.split_whitespace().nth(4)?;
        if let Ok(ip) = ip.parse::<IpAddr>() {
            return Some(ip);
        }
    }
    None
}

struct Inner {
    rtc: Rtc,
    socket: UdpSocket,
    /// Local candidate address used as the receive destination for ICE. With a
    /// wildcard (`0.0.0.0`) bind this differs from `socket.local_addr()`.
    candidate_addr: SocketAddr,
    caps: SessionCaps,
    remote_sdp: Option<String>,
    channels: HashMap<String, ChannelId>,
    input_channel: Option<ChannelId>,
    mouse_channel: Option<ChannelId>,
    video_mid: Option<Mid>,
    next_timeout: Instant,
    host_event_cb: Option<HostEventCallback>,
    input_event_cb: Option<InputEventCallback>,
    media_cb: Option<MediaCallback>,
    keyframe_requested: bool,
}

impl Inner {
    /// `bind = None` binds `0.0.0.0:0` (INADDR_ANY, routable on any interface).
    /// `peer_hint` is the remote peer IP used to pick a reachable local IP for
    /// the ICE host candidate, since str0m rejects an unspecified candidate.
    fn new(
        caps: SessionCaps,
        bind: Option<IpAddr>,
        peer_hint: Option<IpAddr>,
    ) -> Result<Self, SessionError> {
        let socket_ip = bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let socket =
            UdpSocket::bind((socket_ip, 0)).or_else(|_| UdpSocket::bind("127.0.0.1:0"))?;
        let socket_addr = socket.local_addr()?;
        let candidate_ip = if !socket_addr.ip().is_unspecified() {
            socket_addr.ip()
        } else {
            peer_hint
                .and_then(local_ip_toward)
                .or_else(default_route_ip)
                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
        };
        let local_addr = SocketAddr::new(candidate_ip, socket_addr.port());
        let rtc = rtc_for(&caps);
        let mut inner = Self {
            rtc,
            socket,
            candidate_addr: local_addr,
            caps,
            remote_sdp: None,
            channels: HashMap::new(),
            input_channel: None,
            mouse_channel: None,
            video_mid: None,
            next_timeout: Instant::now(),
            host_event_cb: None,
            input_event_cb: None,
            media_cb: None,
            keyframe_requested: false,
        };
        let candidate = Candidate::host(local_addr, "udp")
            .map_err(|e| SessionError::Candidate(e.to_string()))?;
        inner.rtc.add_local_candidate(candidate);
        inner.drain()?;
        Ok(inner)
    }

    /// Mutate-then-drain: drain str0m output until the next timeout.
    fn drain(&mut self) -> Result<(), SessionError> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(t) => {
                    self.next_timeout = t;
                    return Ok(());
                }
                Output::Transmit(t) => {
                    self.socket.send_to(&t.contents, t.destination)?;
                }
                Output::Event(ev) => self.handle_event(ev),
            }
        }
    }

    fn handle_event(&mut self, ev: Event) {
        match ev {
            Event::ChannelOpen(id, label) => {
                match label.as_str() {
                    INPUT_CHANNEL => self.input_channel = Some(id),
                    MOUSE_CHANNEL => self.mouse_channel = Some(id),
                    _ => {}
                }
                self.channels.insert(label, id);
            }
            Event::ChannelData(data) => self.dispatch_channel_data(data),
            Event::MediaData(d) => {
                // On the controller (answerer of a remote offer) str0m does not
                // emit MediaAdded, so learn the video mid from the first sample;
                // without it request_video_keyframe() fails with NoVideoMedia.
                if self.video_mid.is_none() {
                    self.video_mid = Some(d.mid);
                }
                if let Some(cb) = self.media_cb.as_mut() {
                    cb(MediaSample {
                        mid: d.mid,
                        time: d.time,
                        data: d.data.clone(),
                        keyframe: d.is_keyframe(),
                    });
                }
            }
            Event::KeyframeRequest(_) => {
                self.keyframe_requested = true;
            }
            Event::MediaAdded(m) => {
                if m.kind == MediaKind::Video && self.video_mid.is_none() {
                    self.video_mid = Some(m.mid);
                }
            }
            _ => {}
        }
    }

    fn dispatch_channel_data(&mut self, data: ChannelData) {
        let is_input = Some(data.id) == self.input_channel;
        let is_mouse = Some(data.id) == self.mouse_channel;
        if !is_input && !is_mouse {
            return;
        }
        if let Some(cb) = self.input_event_cb.as_mut() {
            if let Ok(ev) = InputEvent::decode(&data.data) {
                cb(ev);
            }
        } else if is_input {
            if let Some(cb) = self.host_event_cb.as_mut() {
                if let Ok(ev) = HostEvent::decode(&data.data) {
                    cb(ev);
                }
            }
        }
    }

    fn write_channel(
        &mut self,
        channel: Option<ChannelId>,
        name: &'static str,
        bytes: &[u8],
    ) -> Result<(), SessionError> {
        let id = channel.ok_or(SessionError::ChannelNotOpen(name))?;
        let accepted = {
            let mut ch = self
                .rtc
                .channel(id)
                .ok_or(SessionError::ChannelNotOpen(name))?;
            ch.write(true, bytes)?
        };
        if !accepted {
            return Err(SessionError::WouldBlock);
        }
        self.drain()
    }

    fn handle_events(&mut self) -> Result<(), SessionError> {
        self.drain()
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), SessionError> {
        self.rtc.handle_input(Input::Timeout(now))?;
        self.drain()
    }

    fn poll_udp(&mut self, read_timeout: Duration) -> Result<bool, SessionError> {
        let wait = read_timeout.max(Duration::from_millis(1));
        self.socket.set_read_timeout(Some(wait))?;
        let mut buf = [0u8; 2000];
        match self.socket.recv_from(&mut buf) {
            Ok((n, source)) => {
                let destination = self.candidate_addr;
                let receive = Receive::new(Protocol::Udp, source, destination, &buf[..n])
                    .map_err(|e| SessionError::Datagram(e.to_string()))?;
                self.rtc
                    .handle_input(Input::Receive(Instant::now(), receive))?;
                self.drain()?;
                Ok(true)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                self.drain()?;
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn channel_config(&mut self, label: &str) -> Option<ChannelConfig> {
        let id = *self.channels.get(label)?;
        self.rtc.channel(id).and_then(|c| c.config().cloned())
    }

    fn write_video(
        &mut self,
        wallclock: Instant,
        rtp_time: MediaTime,
        data: Vec<u8>,
    ) -> Result<(), SessionError> {
        let mid = self.video_mid.ok_or(SessionError::NoVideoMedia)?;
        let writer = self.rtc.writer(mid).ok_or(SessionError::NoVideoMedia)?;
        let pt = writer
            .payload_params()
            .find(|p| p.spec().codec.is_video())
            .map(|p| p.pt())
            .ok_or(SessionError::NoVideoMedia)?;
        writer.write(pt, wallclock, rtp_time, data)?;
        self.drain()
    }
}

/// Entry points for creating a session wrapping str0m.
pub struct TailySession;

impl TailySession {
    /// Controller side: build an offer, exchange it over `transport`, accept
    /// the answer, and return a drivable [`Controller`].
    pub fn connect_as_controller<T: SignalingTransport>(
        caps: &SessionCaps,
        transport: &mut T,
    ) -> Result<Controller, SessionError> {
        Self::connect_as_controller_on(caps, transport, None)
    }

    /// Controller side, binding the UDP socket to `bind` (`None` = `0.0.0.0:0`,
    /// routable on any interface).
    pub fn connect_as_controller_on<T: SignalingTransport>(
        caps: &SessionCaps,
        transport: &mut T,
        bind: Option<IpAddr>,
    ) -> Result<Controller, SessionError> {
        let hint = if bind.is_none() {
            transport.remote_ip()
        } else {
            None
        };
        let mut inner = Inner::new(caps.clone(), bind, hint)?;

        let (offer, pending) = {
            let mut api = inner.rtc.sdp_api();
            api.add_channel_with_config(input_channel_config());
            api.add_channel_with_config(mouse_channel_config());
            let video = media_kind_for(TrackKind::Video(caps.codec.codec));
            api.add_media(video, Direction::SendRecv, None, None, None);
            if caps.audio {
                let audio = media_kind_for(TrackKind::Audio);
                api.add_media(audio, Direction::SendRecv, None, None, None);
            }
            api.apply().ok_or(SessionError::NoChanges)?
        };
        inner.drain()?;

        let answer_sdp = transport.exchange(&offer.to_sdp_string())?;
        inner.remote_sdp = Some(answer_sdp.clone());
        let answer = SdpAnswer::from_sdp_string(&answer_sdp)
            .map_err(|e| SessionError::Sdp(e.to_string()))?;
        inner.rtc.sdp_api().accept_answer(pending, answer)?;
        inner.drain()?;

        Ok(Controller { inner })
    }

    /// Host side: accept `offer_sdp`, returning the drivable [`Host`] and the
    /// answer SDP to send back to the controller.
    pub fn accept_as_host(
        caps: &SessionCaps,
        offer_sdp: &str,
    ) -> Result<(Host, String), SessionError> {
        Self::accept_as_host_on(caps, offer_sdp, None)
    }

    /// Host side, binding the UDP socket to `local_ip` (`None` = `0.0.0.0:0`,
    /// routable on any interface). Falls back to loopback if the bind fails.
    pub fn accept_as_host_on(
        caps: &SessionCaps,
        offer_sdp: &str,
        local_ip: Option<IpAddr>,
    ) -> Result<(Host, String), SessionError> {
        let hint = if local_ip.is_none() {
            first_candidate_ip(offer_sdp)
        } else {
            None
        };
        let mut inner = Inner::new(caps.clone(), local_ip, hint)?;
        let offer = SdpOffer::from_sdp_string(offer_sdp)
            .map_err(|e| SessionError::Sdp(e.to_string()))?;
        let answer = inner.rtc.sdp_api().accept_offer(offer)?;
        inner.drain()?;
        let answer_sdp = answer.to_sdp_string();
        Ok((Host { inner }, answer_sdp))
    }
}

macro_rules! impl_session_common {
    ($ty:ident) => {
        impl $ty {
            /// Drain pending str0m output: transmit UDP, dispatch events and
            /// invoke registered callbacks.
            pub fn handle_events(&mut self) -> Result<(), SessionError> {
                self.inner.handle_events()
            }

            /// Next deadline returned by str0m; pass this to `poll_udp`.
            pub fn poll_timeout(&self) -> Instant {
                self.inner.next_timeout
            }

            /// Advance the engine to `now` and drain.
            pub fn handle_timeout(&mut self, now: Instant) -> Result<(), SessionError> {
                self.inner.handle_timeout(now)
            }

            /// Wait up to `read_timeout` for one UDP datagram and feed it to
            /// str0m. Returns `true` if a datagram was received.
            pub fn poll_udp(&mut self, read_timeout: Duration) -> Result<bool, SessionError> {
                self.inner.poll_udp(read_timeout)
            }

            pub fn is_connected(&self) -> bool {
                self.inner.rtc.is_connected()
            }

            pub fn caps(&self) -> &SessionCaps {
                &self.inner.caps
            }

            pub fn local_addr(&self) -> Result<SocketAddr, SessionError> {
                Ok(self.inner.socket.local_addr()?)
            }

            /// True once the named data channel has opened.
            pub fn channel_open(&self, label: &str) -> bool {
                self.inner.channels.contains_key(label)
            }

            /// Negotiated config for a channel that has opened.
            pub fn channel_config(&mut self, label: &str) -> Option<ChannelConfig> {
                self.inner.channel_config(label)
            }

            /// Register a callback invoked for each depayloaded media access
            /// unit received from the remote peer.
            pub fn on_media_data(&mut self, cb: impl FnMut(MediaSample) + Send + 'static) {
                self.inner.media_cb = Some(Box::new(cb));
            }

            /// True if the remote peer requested a keyframe since the last
            /// call (consumes the flag).
            pub fn take_keyframe_request(&mut self) -> bool {
                std::mem::take(&mut self.inner.keyframe_requested)
            }
        }
    };
}

/// Controller side of an established session.
pub struct Controller {
    inner: Inner,
}

impl_session_common!(Controller);

impl Controller {
    /// Encode `event` and write it to the appropriate data channel.
    ///
    /// Pointer moves go to the unordered `mouse` channel when it is open, all
    /// other events go to the reliable ordered `input` channel (upstream
    /// semantics).
    pub fn send_input(&mut self, event: InputEvent) -> Result<(), SessionError> {
        let prefer_mouse = matches!(event, InputEvent::MouseMove { .. });
        let frame = event.encode().map_err(|e| SessionError::Datagram(e.to_string()))?;
        if prefer_mouse && self.inner.mouse_channel.is_some() {
            let channel = self.inner.mouse_channel;
            self.inner.write_channel(channel, MOUSE_CHANNEL, &frame)
        } else {
            let channel = self.inner.input_channel;
            self.inner.write_channel(channel, INPUT_CHANNEL, &frame)
        }
    }

    /// Remote SDP document received for this session (the host answer for a
    /// controller), when exchanged via a [`SignalingTransport`].
    pub fn remote_sdp(&self) -> Option<&str> {
        self.inner.remote_sdp.as_deref()
    }

    /// Register a callback invoked for each decoded [`HostEvent`] received on
    /// the `input` channel.
    pub fn on_host_event(&mut self, cb: impl FnMut(HostEvent) + Send + 'static) {
        self.inner.host_event_cb = Some(Box::new(cb));
    }

    /// Send a PLI keyframe request for the remote video track.
    pub fn request_video_keyframe(&mut self) -> Result<(), SessionError> {
        let mid = self.inner.video_mid.ok_or(SessionError::NoVideoMedia)?;
        {
            let mut writer = self
                .inner
                .rtc
                .writer(mid)
                .ok_or(SessionError::NoVideoMedia)?;
            writer.request_keyframe(None, KeyframeRequestKind::Pli)?;
        }
        self.inner.drain()
    }
}

/// Host side of an established session.
pub struct Host {
    inner: Inner,
}

impl_session_common!(Host);

impl Host {
    /// Register a callback invoked for each decoded [`InputEvent`] received on
    /// the `input` or `mouse` channel.
    pub fn on_input_event(&mut self, cb: impl FnMut(InputEvent) + Send + 'static) {
        self.inner.input_event_cb = Some(Box::new(cb));
    }

    /// Encode `event` and write it to the reliable `input` channel.
    pub fn send_host_event(&mut self, event: HostEvent) -> Result<(), SessionError> {
        let frame = event.encode().map_err(|e| SessionError::Datagram(e.to_string()))?;
        let channel = self.inner.input_channel;
        self.inner.write_channel(channel, INPUT_CHANNEL, &frame)
    }

    /// Write one encoded video frame (Annex-B H.264 access unit) to the
    /// negotiated video track. `rtp_time` is in the 90 kHz video clock.
    pub fn write_video(
        &mut self,
        wallclock: Instant,
        rtp_time: MediaTime,
        data: Vec<u8>,
    ) -> Result<(), SessionError> {
        self.inner.write_video(wallclock, rtp_time, data)
    }
}
