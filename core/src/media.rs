//! Media track stubs and RTP clock rates.

use crate::handshake::Codec;

/// RTP clock rate for video tracks (90 kHz).
pub const VIDEO_CLOCK_RATE: u32 = 90_000;
/// RTP clock rate for Opus audio (48 kHz).
pub const OPUS_CLOCK_RATE: u32 = 48_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video(Codec),
    Audio,
}

impl TrackKind {
    pub fn clock_rate(self) -> u32 {
        match self {
            TrackKind::Video(_) => VIDEO_CLOCK_RATE,
            TrackKind::Audio => OPUS_CLOCK_RATE,
        }
    }
}
