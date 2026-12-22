//! Peer capability handshake.
//!
//! Taily peers are not locked to a role: each side declares whether it can
//! host (stream + accept input), control (decode + send input), or both.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Codec {
    H264,
    H265,
}

/// One codec entry in a peer's preference list (highest preference first).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecPref {
    pub codec: Codec,
    /// H.264 profile_idc / H.265 profile_id, if constrained.
    pub profile_id: Option<u32>,
    /// H.264 packetization-mode (0 or 1).
    pub packetization_mode: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCaps {
    pub peer_name: String,
    pub is_host: bool,
    pub is_controller: bool,
    /// Preference order, highest first.
    pub codecs: Vec<CodecPref>,
    /// 0 = unspecified / unlimited.
    pub max_fps: u16,
    /// 0 = unspecified / unlimited.
    pub max_bitrate_mbps: u16,
    pub audio: bool,
    pub display_id: u16,
}

/// Intersection of both peers' capabilities for the established session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCaps {
    pub codec: CodecPref,
    pub audio: bool,
    pub max_fps: u16,
    pub max_bitrate_mbps: u16,
    pub display_id: u16,
    /// Local peer streams to remote (local host, remote controller).
    pub local_hosts: bool,
    /// Local peer controls remote (local controller, remote host).
    pub local_controls: bool,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NegotiateError {
    #[error("no common codec offered by both peers")]
    NoCommonCodec,
    #[error("no compatible roles: at least one peer must host and the other must control")]
    NoCompatibleRoles,
}

/// Negotiate the session caps.
///
/// The chosen codec is the first entry in `local.codecs` (preference order)
/// that the remote also offers, so H265 wins over H264 when both prefer it.
/// Both directions may be active simultaneously.
pub fn negotiate(local: &PeerCaps, remote: &PeerCaps) -> Result<SessionCaps, NegotiateError> {
    let local_hosts = local.is_host && remote.is_controller;
    let local_controls = local.is_controller && remote.is_host;
    if !local_hosts && !local_controls {
        return Err(NegotiateError::NoCompatibleRoles);
    }

    let codec = local
        .codecs
        .iter()
        .find(|lp| {
            remote
                .codecs
                .iter()
                .any(|rp| rp.codec == lp.codec && profiles_compatible(lp, rp))
        })
        .cloned()
        .ok_or(NegotiateError::NoCommonCodec)?;

    Ok(SessionCaps {
        codec,
        audio: local.audio && remote.audio,
        max_fps: min_unspecified(local.max_fps, remote.max_fps),
        max_bitrate_mbps: min_unspecified(local.max_bitrate_mbps, remote.max_bitrate_mbps),
        display_id: local.display_id,
        local_hosts,
        local_controls,
    })
}

fn profiles_compatible(a: &CodecPref, b: &CodecPref) -> bool {
    match (a.profile_id, b.profile_id) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

/// Minimum of two limits where 0 means unspecified/unlimited.
fn min_unspecified(a: u16, b: u16) -> u16 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (x, y) => x.min(y),
    }
}
