//! Taily shared protocol core.
//!
//! Peers are symmetric: any peer may be host, controller, or both.
//! Modules:
//! - [`handshake`]: capability exchange and codec negotiation
//! - [`input`]: binary input / host event framing (upstream TailRemote compatible)
//! - [`media`]: track kinds and RTP clock rates

/// Re-exported WebRTC transport used by higher layers.
pub use str0m;

pub mod handshake;
pub mod http_server;
pub mod input;
pub mod media;
pub mod session;
pub mod signaling;
