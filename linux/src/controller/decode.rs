//! Video decoders for the controller role.
//!
//! P2b ships a software H.264 decoder (`openh264`, the same crate used for the
//! host encoder) and converts I420 to BGRA through the shared fixed-point
//! converter in [`crate::host::csc`]. H.265 is negotiated by core but not
//! decoded yet (returns no frames).

use openh264::decoder::Decoder as H264Decoder;
use openh264::formats::YUVSource;

use crate::frame::Frame;
use crate::host::csc::i420_to_bgra;

/// One decoded-video sink: consumes one codec chunk, yields zero or more BGRA
/// frames (a chunk may carry no picture until the next keyframe).
pub trait Decoder: Send {
    fn decode(&mut self, chunk: &[u8], keyframe_hint: bool) -> Vec<Frame>;
}

/// Software H.264 decoder backed by `openh264`.
pub struct OpenH264Decoder {
    dec: H264Decoder,
}

impl OpenH264Decoder {
    pub fn new() -> Result<Self, String> {
        let dec = H264Decoder::new().map_err(|e| e.to_string())?;
        Ok(Self { dec })
    }
}

impl Decoder for OpenH264Decoder {
    fn decode(&mut self, chunk: &[u8], _keyframe_hint: bool) -> Vec<Frame> {
        if chunk.is_empty() {
            return Vec::new();
        }
        match self.dec.decode(chunk) {
            Ok(Some(yuv)) => {
                let (w, h) = yuv.dimensions();
                if w == 0 || h == 0 {
                    return Vec::new();
                }
                let (y_stride, uv_stride, _) = yuv.strides();
                // Guard against planes shorter than the advertised dimensions.
                if yuv.y().len() < y_stride * h || yuv.u().len() < uv_stride * (h / 2) {
                    return Vec::new();
                }
                vec![i420_to_bgra(
                    yuv.y(),
                    yuv.u(),
                    yuv.v(),
                    w,
                    h,
                    y_stride,
                    uv_stride,
                )]
            }
            Ok(None) => Vec::new(),
            Err(e) => {
                eprintln!("decode error: {e}");
                Vec::new()
            }
        }
    }
}

/// H.265 placeholder (not implemented in P2b).
#[derive(Debug, Default)]
pub struct OpenH265Decoder;

impl OpenH265Decoder {
    pub fn new() -> Self {
        Self
    }
}

impl Decoder for OpenH265Decoder {
    fn decode(&mut self, _chunk: &[u8], _keyframe_hint: bool) -> Vec<Frame> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::csc::bgra_to_i420;
    use crate::host::encode::{Encoder, OpenH264Encoder};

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
    fn encodes_then_decodes_keyframe() {
        let mut enc = OpenH264Encoder::new(64, 48, 30, 1_000_000).expect("encoder");
        let mut dec = OpenH264Decoder::new().expect("decoder");
        let frame = test_frame(64, 48, 40);
        let chunks = enc.encode_frame(&frame, true).expect("encode");
        let frames = dec.decode(&chunks[0].data, chunks[0].is_keyframe);
        assert_eq!(frames.len(), 1, "keyframe must decode to one frame");
        assert_eq!((frames[0].width, frames[0].height), (64, 48));
        assert_eq!(frames[0].bgra.len(), 64 * 48 * 4);
        // Alpha is opaque everywhere.
        assert!(frames[0].bgra.chunks(4).all(|p| p[3] == 0xff));
    }

    #[test]
    fn bgra_i420_bgra_roundtrip_is_close() {
        let src = test_frame(32, 32, 100);
        let yuv = bgra_to_i420(&src);
        let w = 32usize;
        let h = 32usize;
        let (y, rest) = yuv.split_at(w * h);
        let (u, v) = rest.split_at(w * h / 4);
        let out = i420_to_bgra(y, u, v, w, h, w, w / 2);
        let mut max_err = 0i32;
        for (a, b) in src.bgra.chunks(4).zip(out.bgra.chunks(4)) {
            for c in 0..3 {
                max_err = max_err.max((a[c] as i32 - b[c] as i32).abs());
            }
        }
        assert!(max_err <= 8, "roundtrip luminance error too large: {max_err}");
    }
}
