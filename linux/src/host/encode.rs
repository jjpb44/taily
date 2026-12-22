//! Video encoders.
//!
//! P2a ships a software H.264 encoder (`openh264`, pure Rust + bundled C,
//! musl-friendly). Hardware VA-API lives behind the `vaapi` cargo feature as a
//! compiling stub for a later milestone.

use openh264::encoder::{
    BitRate, Complexity, Encoder as H264Encoder, EncoderConfig, FrameRate, FrameType,
    IntraFramePeriod, UsageType,
};
use openh264::formats::YUVBuffer;
use openh264::OpenH264API;
use thiserror::Error;

use crate::frame::Frame;
use super::csc::bgra_to_i420;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedChunk {
    /// Annex-B H.264 access unit (SPS/PPS/IDR/slice), ready for str0m's
    /// frame-level `Writer::write`.
    pub data: Vec<u8>,
    pub is_keyframe: bool,
}

#[derive(Debug, Error)]
pub enum EncoderError {
    #[error("encoder unavailable: {0}")]
    Unavailable(String),
    #[error("encode failed: {0}")]
    Encode(String),
}

pub trait Encoder: Send {
    fn encode_frame(
        &mut self,
        frame: &Frame,
        force_key: bool,
    ) -> Result<Vec<EncodedChunk>, EncoderError>;
}

/// Software H.264 encoder backed by `openh264`.
pub struct OpenH264Encoder {
    enc: H264Encoder,
    width: usize,
    height: usize,
}

impl OpenH264Encoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self, EncoderError> {
        let width = (width & !1) as usize;
        let height = (height & !1) as usize;
        if width < 16 || height < 16 {
            return Err(EncoderError::Unavailable(format!(
                "frame too small for H.264: {width}x{height}"
            )));
        }
        let fps = fps.max(1);
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps.max(100_000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .complexity(Complexity::Low)
            .skip_frames(false)
            // Latency tuning: longer periodic IDR (6 s) instead of 2 s so
            // steady-state encode does not pay a ~75 ms intra frame every 2 s;
            // recovery relies on PLI-driven `force_key` (session start and
            // controller keyframe requests) plus this periodic fallback.
            // Note: `openh264` 0.9.10 (`openh264-sys2` 2.7.0 bindings) exposes
            // no `bEnableIntraRefresh`/`uiIntraRefreshInterval`, so intra
            // refresh cannot be enabled through the crate; periodic IDR + PLI
            // is the honest supported path.
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 6));
        let enc = H264Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| EncoderError::Unavailable(e.to_string()))?;
        Ok(Self {
            enc,
            width,
            height,
        })
    }
}

impl Encoder for OpenH264Encoder {
    fn encode_frame(
        &mut self,
        frame: &Frame,
        force_key: bool,
    ) -> Result<Vec<EncodedChunk>, EncoderError> {
        let w = (frame.width as usize & !1).min(self.width);
        let h = (frame.height as usize & !1).min(self.height);
        // Materialise the truncated frame dimensions if the source shrank.
        let yuv = if w == frame.width as usize && h == frame.height as usize {
            bgra_to_i420(frame)
        } else {
            let trimmed = Frame {
                bgra: frame.bgra.clone(),
                width: w as u32,
                height: h as u32,
                stride: frame.stride,
                keyframe_hint: frame.keyframe_hint,
            };
            bgra_to_i420(&trimmed)
        };
        let yuv = YUVBuffer::from_vec(yuv, w, h);
        if force_key {
            self.enc.force_intra_frame();
        }
        let bitstream = self
            .enc
            .encode(&yuv)
            .map_err(|e| EncoderError::Encode(e.to_string()))?;
        let is_keyframe = force_key || matches!(bitstream.frame_type(), FrameType::IDR);
        let data = bitstream.to_vec();
        if data.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![EncodedChunk { data, is_keyframe }])
    }
}

/// VA-API hardware encoder placeholder. Compiles with `--features vaapi`;
/// returns [`EncoderError::Unavailable`] until the libva/VA-API path lands.
#[cfg(feature = "vaapi")]
pub struct VaapiEncoder {
    _width: u32,
    _height: u32,
}

#[cfg(feature = "vaapi")]
impl VaapiEncoder {
    pub fn new(width: u32, height: u32) -> Result<Self, EncoderError> {
        if pkg_config_libva_present() {
            Err(EncoderError::Unavailable(format!(
                "VA-API encoder stub ({width}x{height}): libva detected, implementation pending"
            )))
        } else {
            Err(EncoderError::Unavailable(format!(
                "VA-API encoder stub ({width}x{height}): libva not detected"
            )))
        }
    }
}

#[cfg(feature = "vaapi")]
impl Encoder for VaapiEncoder {
    fn encode_frame(
        &mut self,
        _frame: &Frame,
        _force_key: bool,
    ) -> Result<Vec<EncodedChunk>, EncoderError> {
        Err(EncoderError::Unavailable(
            "VA-API encoder stub: encode pending".into(),
        ))
    }
}

/// Probe at runtime whether a libva shared object exists (no link-time dep).
#[cfg(feature = "vaapi")]
fn pkg_config_libva_present() -> bool {
    std::process::Command::new("pkg-config")
        .args(["--exists", "libva"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Find Annex-B NAL units in `data`, returning their nal_unit_type values.
pub fn nal_unit_types(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        if let Some(b) = data.get(i + start_len) {
            out.push(b & 0x1f);
        }
        i += start_len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_frame(w: u32, h: u32, shade: u8) -> Frame {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for i in 0..(w * h) as usize {
            let v = shade.wrapping_add((i % 16) as u8);
            bgra.extend_from_slice(&[v, v.wrapping_mul(2), v / 2, 255]);
        }
        Frame {
            bgra,
            width: w,
            height: h,
            stride: w * 4,
            keyframe_hint: false,
        }
    }

    #[test]
    fn openh264_smoke_two_frames_keyframe_has_sps_and_idr() {
        let mut enc = OpenH264Encoder::new(64, 48, 30, 1_000_000).expect("encoder");
        let f0 = test_frame(64, 48, 10);
        let f1 = test_frame(64, 48, 80);

        let chunks0 = enc.encode_frame(&f0, true).expect("encode keyframe");
        assert_eq!(chunks0.len(), 1, "one chunk per frame");
        assert!(chunks0[0].is_keyframe, "forced keyframe flagged");
        assert!(!chunks0[0].data.is_empty(), "bitstream non-empty");
        let types = nal_unit_types(&chunks0[0].data);
        assert!(types.contains(&7), "SPS present in keyframe: {types:?}");
        assert!(types.contains(&5), "IDR present in keyframe: {types:?}");

        let chunks1 = enc.encode_frame(&f1, false).expect("encode delta");
        assert_eq!(chunks1.len(), 1);
        assert!(!chunks1[0].data.is_empty(), "delta bitstream non-empty");
        let types1 = nal_unit_types(&chunks1[0].data);
        assert!(
            !types1.contains(&5) || chunks1[0].is_keyframe,
            "non-forced frame should generally be delta: {types1:?}"
        );
    }

    #[test]
    fn openh264_rejects_tiny_frame() {
        assert!(OpenH264Encoder::new(8, 8, 30, 1_000_000).is_err());
    }
}
