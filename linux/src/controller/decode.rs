//! Video decoders for the controller role.
//!
//! Default build: software H.264 via `openh264` (the same crate used for the
//! host encoder) and conversion through the shared fixed-point converter in
//! [`crate::host::csc`].
//!
//! With the `vaapi` cargo feature: H.264 and HEVC decode through VA-API via
//! `ffmpeg-next` (hardware `AV_HWDEVICE_TYPE_VAAPI` surfaces transferred to
//! NV12 and converted by `nv12_to_bgra`). [`DecoderFactory::best`] probes
//! VA-API at runtime and falls back to [`OpenH264Decoder`] for H.264 when no
//! driver is available; HEVC has no software fallback and returns a clear
//! error instead.

use openh264::decoder::Decoder as H264Decoder;
use openh264::formats::YUVSource;
use taily_core::handshake::Codec;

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

/// H.265 placeholder (not implemented in P2b; used only without `vaapi`).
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

/// Which decoder a codec/availability pair should use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderBackend {
    Vaapi,
    OpenH264,
    OpenH265,
}

/// Pure backend-selection rule, split out so tests don't need real VA-API.
///
/// H.264 prefers VA-API and otherwise falls back to software `openh264`.
/// HEVC requires VA-API: `openh264` cannot decode H.265 and there is no
/// software fallback in the default build.
pub fn choose_backend(codec: Codec, vaapi_available: bool) -> Result<DecoderBackend, String> {
    match (codec, vaapi_available) {
        (Codec::H264, true) => Ok(DecoderBackend::Vaapi),
        (Codec::H264, false) => Ok(DecoderBackend::OpenH264),
        (Codec::H265, true) => Ok(DecoderBackend::Vaapi),
        (Codec::H265, false) => Err(
            "H265/HEVC decode requires VA-API (build with `--features vaapi` and a working \
             VA-API driver); openh264 can only decode H.264"
                .to_string(),
        ),
    }
}

/// Runtime decoder factory used by `watch` and the benchmark harness.
pub struct DecoderFactory;

impl DecoderFactory {
    /// Pick the best decoder available for the negotiated `codec`.
    pub fn best(codec: Codec) -> Result<Box<dyn Decoder>, String> {
        #[cfg(feature = "vaapi")]
        {
            match VaapiDecoder::new(codec) {
                Ok(dec) => return Ok(Box::new(dec)),
                Err(e) => eprintln!("taily: VA-API unavailable for {codec:?}: {e}"),
            }
        }
        match choose_backend(codec, false)? {
            DecoderBackend::OpenH264 => Ok(Box::new(
                OpenH264Decoder::new().map_err(|e| format!("h264 decoder: {e}"))?,
            )),
            DecoderBackend::OpenH265 => Ok(Box::new(OpenH265Decoder::new())),
            DecoderBackend::Vaapi => unreachable!("vaapi requested without feature"),
        }
    }
}

#[cfg(feature = "vaapi")]
mod vaapi {
    use std::ptr;

    use ffmpeg_next::ffi::*;
    use ffmpeg_next::util::format::Pixel;
    use taily_core::handshake::Codec;

    use super::Decoder;
    use crate::frame::Frame;
    use crate::host::csc::{i420_to_bgra, nv12_to_bgra};

    /// VA-API decoder (H.264 and HEVC) through `ffmpeg-next`.
    ///
    /// Decoding happens on VA-API surfaces; each frame is transferred to an
    /// NV12 software frame (`av_hwframe_transfer_data`) and converted to BGRA
    /// by [`nv12_to_bgra`]. [`VaapiDecoder::new`] fails if no VA-API device
    /// can be initialised so [`super::DecoderFactory::best`] can fall back.
    pub struct VaapiDecoder {
        decoder: ffmpeg_next::decoder::Video,
    }

    unsafe extern "C" fn get_format_vaapi(
        _ctx: *mut AVCodecContext,
        fmt: *const AVPixelFormat,
    ) -> AVPixelFormat {
        if !fmt.is_null() {
            let mut p = fmt;
            while *p != AVPixelFormat::AV_PIX_FMT_NONE {
                if *p == AVPixelFormat::AV_PIX_FMT_VAAPI {
                    return *p;
                }
                p = p.add(1);
            }
            return *fmt;
        }
        AVPixelFormat::AV_PIX_FMT_VAAPI
    }

    /// Create a VA-API hw device, trying the default DRM node then
    /// `/dev/dri/renderD128` explicitly.
    unsafe fn create_vaapi_device() -> Result<*mut AVBufferRef, String> {
        let mut dev: *mut AVBufferRef = ptr::null_mut();
        let ret = av_hwdevice_ctx_create(
            &mut dev,
            AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            ptr::null(),
            ptr::null_mut(),
            0,
        );
        if ret >= 0 {
            return Ok(dev);
        }
        let first = ffmpeg_next::Error::from(ret);
        let node = c"/dev/dri/renderD128";
        let ret = av_hwdevice_ctx_create(
            &mut dev,
            AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            node.as_ptr(),
            ptr::null_mut(),
            0,
        );
        if ret >= 0 {
            return Ok(dev);
        }
        Err(format!(
            "av_hwdevice_ctx_create failed: default={first}, renderD128={}",
            ffmpeg_next::Error::from(ret)
        ))
    }

    impl VaapiDecoder {
        pub fn new(codec: Codec) -> Result<Self, String> {
            ffmpeg_next::init().map_err(|e| format!("ffmpeg init: {e}"))?;
            let id = match codec {
                Codec::H264 => ffmpeg_next::codec::Id::H264,
                Codec::H265 => ffmpeg_next::codec::Id::HEVC,
            };
            let avcodec = ffmpeg_next::decoder::find(id)
                .ok_or_else(|| format!("ffmpeg has no {codec:?} decoder"))?;
            let mut ctx = ffmpeg_next::codec::context::Context::new_with_codec(avcodec);
            unsafe {
                let raw = ctx.as_mut_ptr();
                let dev = create_vaapi_device()?;
                (*raw).hw_device_ctx = dev;
                (*raw).get_format = Some(get_format_vaapi);
            }
            let decoder = ctx
                .decoder()
                .open_as(avcodec)
                .map_err(|e| format!("open {codec:?} VA-API decoder: {e}"))?
                .video()
                .map_err(|e| format!("{codec:?} decoder is not video: {e}"))?;
            Ok(Self { decoder })
        }
    }

    fn transfer_to_sw(frame: &ffmpeg_next::util::frame::Video) -> Option<ffmpeg_next::util::frame::Video> {
        if frame.format() != Pixel::VAAPI {
            return None;
        }
        let mut sw = ffmpeg_next::util::frame::Video::empty();
        let ret = unsafe { av_hwframe_transfer_data(sw.as_mut_ptr(), frame.as_ptr(), 0) };
        if ret < 0 {
            eprintln!(
                "vaapi: av_hwframe_transfer_data failed: {}",
                ffmpeg_next::Error::from(ret)
            );
            return None;
        }
        Some(sw)
    }

    fn frame_to_bgra(frame: &ffmpeg_next::util::frame::Video) -> Option<Frame> {
        let owned = transfer_to_sw(frame);
        let frame = owned.as_ref().unwrap_or(frame);
        let w = frame.width() as usize;
        let h = frame.height() as usize;
        if w == 0 || h == 0 {
            return None;
        }
        match frame.format() {
            Pixel::NV12 => Some(nv12_to_bgra(
                frame.data(0),
                frame.data(1),
                w,
                h,
                frame.stride(0),
                frame.stride(1),
            )),
            Pixel::YUV420P => Some(i420_to_bgra(
                frame.data(0),
                frame.data(1),
                frame.data(2),
                w,
                h,
                frame.stride(0),
                frame.stride(1),
            )),
            other => {
                eprintln!("vaapi: unexpected decoded pixel format {other:?}");
                None
            }
        }
    }

    impl Decoder for VaapiDecoder {
        fn decode(&mut self, chunk: &[u8], _keyframe_hint: bool) -> Vec<Frame> {
            if chunk.is_empty() {
                return Vec::new();
            }
            let packet = ffmpeg_next::packet::Packet::borrow(chunk);
            if let Err(e) = self.decoder.send_packet(&packet) {
                eprintln!("vaapi: send_packet: {e}");
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut frame = ffmpeg_next::util::frame::Video::empty();
            loop {
                match self.decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        if let Some(f) = frame_to_bgra(&frame) {
                            out.push(f);
                        }
                    }
                    Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => break,
                    Err(ffmpeg_next::Error::Eof) => break,
                    Err(e) => {
                        eprintln!("vaapi: receive_frame: {e}");
                        break;
                    }
                }
            }
            out
        }
    }
}

#[cfg(feature = "vaapi")]
pub use vaapi::VaapiDecoder;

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

    #[test]
    fn backend_selection_prefers_vaapi_and_falls_back_sensibly() {
        assert_eq!(choose_backend(Codec::H264, true).unwrap(), DecoderBackend::Vaapi);
        assert_eq!(choose_backend(Codec::H265, true).unwrap(), DecoderBackend::Vaapi);
        assert_eq!(choose_backend(Codec::H264, false).unwrap(), DecoderBackend::OpenH264);
        let err = choose_backend(Codec::H265, false).unwrap_err();
        assert!(err.contains("VA-API") && err.contains("HEVC"), "{err}");
    }

    #[test]
    fn factory_returns_working_h264_decoder() {
        let mut dec = DecoderFactory::best(Codec::H264).expect("h264 decoder");
        let mut enc = OpenH264Encoder::new(64, 48, 30, 1_000_000).expect("encoder");
        let frame = test_frame(64, 48, 20);
        let chunks = enc.encode_frame(&frame, true).expect("encode");
        let frames = dec.decode(&chunks[0].data, chunks[0].is_keyframe);
        assert_eq!(frames.len(), 1);
    }

    #[cfg(not(feature = "vaapi"))]
    #[test]
    fn factory_h265_without_vaapi_feature_is_clear_error() {
        let err = DecoderFactory::best(Codec::H265).err().expect("h265 requires vaapi");
        assert!(err.contains("VA-API") && err.contains("H265"), "{err}");
    }

    /// Real VA-API smoke test (like the X11 smoke test): run explicitly with
    /// `cargo test --features vaapi -- --ignored`. Fails on machines with no
    /// VA-API driver, which is expected.
    #[cfg(feature = "vaapi")]
    #[test]
    #[ignore = "requires a working VA-API driver/GPU"]
    fn vaapi_decodes_h264_keyframe() {
        let mut enc = OpenH264Encoder::new(64, 48, 30, 1_000_000).expect("encoder");
        let frame = test_frame(64, 48, 40);
        let chunks = enc.encode_frame(&frame, true).expect("encode");
        let mut dec = VaapiDecoder::new(Codec::H264).expect("vaapi h264 decoder");
        let frames = dec.decode(&chunks[0].data, chunks[0].is_keyframe);
        assert_eq!(frames.len(), 1, "VA-API keyframe decode yields one frame");
        assert_eq!((frames[0].width, frames[0].height), (64, 48));
    }

    /// Real VA-API HEVC smoke test; uses a tiny pre-encoded IDR access unit.
    #[cfg(feature = "vaapi")]
    #[test]
    #[ignore = "requires a working VA-API driver/GPU with HEVC decode"]
    fn vaapi_decodes_hevc_keyframe() {
        let mut dec = VaapiDecoder::new(Codec::H265).expect("vaapi hevc decoder");
        // 64x48 HEVC IDR slice (Annex-B: VPS/SPS/PPS/IDR).
        let bitstream = include_bytes!("hevc_64x48_idr.h265");
        let frames = dec.decode(bitstream, true);
        assert_eq!(frames.len(), 1, "VA-API HEVC keyframe decode yields one frame");
        assert_eq!((frames[0].width, frames[0].height), (64, 48));
    }
}
