//! Fixed-point BGRA -> I420 conversion (BT.601 limited range).
//!
//! No FFmpeg / swscale dependency: the coefficients are the standard
//! limited-range BT.601 ones scaled by 256:
//!
//! ```text
//! Y = 16  + ( 66 R + 129 G +  25 B + 128) >> 8
//! U = 128 + (-38 R -  74 G + 112 B + 128) >> 8
//! V = 128 + (112 R -  94 G -  18 B + 128) >> 8
//! ```
//!
//! Chroma is sampled from the top-left pixel of each 2x2 block (nearest
//! neighbour), which is plenty for a screen-share MVP and cheap.

use crate::frame::Frame;

/// Convert one BGRA pixel to (Y, U, V) with BT.601 limited range.
#[inline]
pub fn bgra_pixel_to_yuv(b: u8, g: u8, r: u8) -> (u8, u8, u8) {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    (clamp_u8(y), clamp_u8(u), clamp_u8(v))
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Convert a BGRA frame into a tightly-packed I420 buffer
/// (`Y` = w*h, `U` = (w/2)*(h/2), `V` = (w/2)*(h/2)).
///
/// Dimensions are rounded down to even numbers; frame stride may exceed
/// `width * 4`.
pub fn bgra_to_i420(frame: &Frame) -> Vec<u8> {
    let w = (frame.width as usize) & !1;
    let h = (frame.height as usize) & !1;
    let cw = w / 2;
    let ch = h / 2;
    let mut out = vec![0u8; w * h + 2 * cw * ch];
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    let (u_plane, v_plane) = uv_plane.split_at_mut(cw * ch);
    let stride = frame.stride as usize;

    for row in 0..h {
        let base = row * stride;
        for col in 0..w {
            let p = base + col * 4;
            let (y, _, _) = bgra_pixel_to_yuv(frame.bgra[p], frame.bgra[p + 1], frame.bgra[p + 2]);
            y_plane[row * w + col] = y;
        }
    }

    // Chroma: top-left pixel of each 2x2 block.
    for cy in 0..ch {
        for cx in 0..cw {
            let p = (cy * 2) * stride + (cx * 2) * 4;
            let (_, u, v) =
                bgra_pixel_to_yuv(frame.bgra[p], frame.bgra[p + 1], frame.bgra[p + 2]);
            let idx = cy * cw + cx;
            u_plane[idx] = u;
            v_plane[idx] = v;
        }
    }

    out
}

/// Convert one BT.601 limited-range (Y, U, V) sample to (B, G, R).
///
/// Fixed-point inverse of [`bgra_pixel_to_yuv`] (coefficients scaled by 256):
///
/// ```text
/// R = clamp((298 (Y-16) + 409 (V-128) + 128) >> 8)
/// G = clamp((298 (Y-16) - 100 (U-128) - 208 (V-128) + 128) >> 8)
/// B = clamp((298 (Y-16) + 516 (U-128) + 128) >> 8)
/// ```
#[inline]
pub fn yuv_pixel_to_bgra(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let y = (y as i32 - 16) * 298;
    let u = u as i32 - 128;
    let v = v as i32 - 128;
    let r = (y + 409 * v + 128) >> 8;
    let g = (y - 100 * u - 208 * v + 128) >> 8;
    let b = (y + 516 * u + 128) >> 8;
    (clamp_u8(b), clamp_u8(g), clamp_u8(r))
}

/// Convert strided I420 planes into a tightly packed BGRA [`Frame`].
///
/// `uv_stride` applies to both U and V. Chroma is sampled nearest-neighbour
/// (each 2x2 block shares one U/V sample), symmetric with
/// [`bgra_to_i420`].
pub fn i420_to_bgra(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    width: usize,
    height: usize,
    y_stride: usize,
    uv_stride: usize,
) -> Frame {
    let mut bgra = vec![0u8; width * height * 4];
    for row in 0..height {
        let y_row = row * y_stride;
        let uv_row = (row / 2) * uv_stride;
        let dst_row = row * width * 4;
        for col in 0..width {
            let (b, g, r) = yuv_pixel_to_bgra(
                y_plane[y_row + col],
                u_plane[uv_row + col / 2],
                v_plane[uv_row + col / 2],
            );
            let p = dst_row + col * 4;
            bgra[p] = b;
            bgra[p + 1] = g;
            bgra[p + 2] = r;
            bgra[p + 3] = 0xff;
        }
    }
    Frame {
        bgra,
        width: width as u32,
        height: height as u32,
        stride: width as u32 * 4,
        keyframe_hint: false,
    }
}

/// Convert strided NV12 planes (interleaved U/V) into a tightly packed BGRA
/// [`Frame`]. `uv_stride` is the byte stride of the interleaved UV plane.
/// Chroma is sampled nearest-neighbour, symmetric with [`i420_to_bgra`].
pub fn nv12_to_bgra(
    y_plane: &[u8],
    uv_plane: &[u8],
    width: usize,
    height: usize,
    y_stride: usize,
    uv_stride: usize,
) -> Frame {
    let mut bgra = vec![0u8; width * height * 4];
    for row in 0..height {
        let y_row = row * y_stride;
        let uv_row = (row / 2) * uv_stride;
        let dst_row = row * width * 4;
        for col in 0..width {
            let uv_idx = uv_row + (col / 2) * 2;
            let (b, g, r) = yuv_pixel_to_bgra(
                y_plane[y_row + col],
                uv_plane[uv_idx],
                uv_plane[uv_idx + 1],
            );
            let p = dst_row + col * 4;
            bgra[p] = b;
            bgra[p + 1] = g;
            bgra[p + 2] = r;
            bgra[p + 3] = 0xff;
        }
    }
    Frame {
        bgra,
        width: width as u32,
        height: height as u32,
        stride: width as u32 * 4,
        keyframe_hint: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;

    #[test]
    fn known_colors_bgra_to_yuv() {
        // BT.601 limited range, fixed-point formula above.
        assert_eq!(bgra_pixel_to_yuv(0, 0, 0), (16, 128, 128), "black");
        assert_eq!(bgra_pixel_to_yuv(255, 255, 255), (235, 128, 128), "white");
        // pure red: B=0 G=0 R=255
        assert_eq!(bgra_pixel_to_yuv(0, 0, 255), (82, 90, 240), "red");
        // pure green: B=0 G=255 R=0
        assert_eq!(bgra_pixel_to_yuv(0, 255, 0), (144, 54, 34), "green");
        // pure blue: B=255 G=0 R=0
        assert_eq!(bgra_pixel_to_yuv(255, 0, 0), (41, 240, 110), "blue");
    }

    #[test]
    fn i420_plane_layout_for_solid_red_frame() {
        let w = 4u32;
        let h = 4u32;
        let stride = w * 4;
        let mut bgra = Vec::new();
        for _ in 0..(w * h) {
            bgra.extend_from_slice(&[0, 0, 255, 255]); // BGRA red
        }
        let frame = Frame {
            bgra,
            width: w,
            height: h,
            stride,
            keyframe_hint: false,
        };
        let yuv = bgra_to_i420(&frame);
        assert_eq!(yuv.len(), (w * h + 2 * (w / 2) * (h / 2)) as usize);
        let y_end = (w * h) as usize;
        let uv_end = y_end + ((w / 2) * (h / 2)) as usize;
        assert!(yuv[..y_end].iter().all(|&v| v == 82));
        assert!(yuv[y_end..uv_end].iter().all(|&v| v == 90));
        assert!(yuv[uv_end..].iter().all(|&v| v == 240));
    }

    #[test]
    fn respects_frame_stride() {
        // width 2, stride 12 (one padding pixel per row).
        let frame = Frame {
            bgra: vec![
                0, 0, 255, 255, 0, 0, 255, 255, 9, 9, 9, 9, // row 0 + pad
                0, 0, 255, 255, 0, 0, 255, 255, 9, 9, 9, 9, // row 1 + pad
            ],
            width: 2,
            height: 2,
            stride: 12,
            keyframe_hint: false,
        };
        let yuv = bgra_to_i420(&frame);
        assert_eq!(yuv[..4], [82, 82, 82, 82]);
        assert_eq!(yuv[4], 90);
        assert_eq!(yuv[5], 240);
    }

    #[test]
    fn known_yuv_to_bgra_colors() {
        assert_eq!(yuv_pixel_to_bgra(16, 128, 128), (0, 0, 0), "black");
        assert_eq!(yuv_pixel_to_bgra(235, 128, 128), (255, 255, 255), "white");
        let (b, g, r) = yuv_pixel_to_bgra(82, 90, 240);
        assert_eq!((b, g), (0, 1), "red: blue/green near zero");
        assert!(r >= 254, "red: r near 255, got {r}");
        let (b, g, r) = yuv_pixel_to_bgra(144, 54, 34);
        assert!(g >= 254, "green: g near 255, got {g}");
        assert!(r <= 1 && b <= 1, "green: r/b near zero, got ({r},{b})");
        let (b, g, r) = yuv_pixel_to_bgra(41, 240, 110);
        assert!(b >= 254, "blue: b near 255, got {b}");
        assert!(r <= 1 && g <= 1, "blue: r/g near zero, got ({r},{g})");
    }

    #[test]
    fn roundtrip_i420_to_bgra_respects_strides() {
        // 2x2 red block encoded into padded I420 (y_stride 4, uv_stride 2).
        let y = [82u8, 82, 0, 0, 82, 82, 0, 0];
        let u = [90u8, 0];
        let v = [240u8, 0];
        let frame = i420_to_bgra(&y, &u, &v, 2, 2, 4, 2);
        assert_eq!((frame.width, frame.height, frame.stride), (2, 2, 8));
        assert_eq!(frame.pixel(0, 0), [0, 1, 255, 255]);
        assert_eq!(frame.pixel(1, 1), [0, 1, 255, 255]);
    }

    #[test]
    fn nv12_interleaved_chroma_matches_i420() {
        // 2x2 red block: Y=82, U=90, V=240. NV12 stores UV as [U, V] pairs.
        let y = [82u8; 4];
        let uv = [90u8, 240];
        let frame = nv12_to_bgra(&y, &uv, 2, 2, 2, 2);
        assert_eq!((frame.width, frame.height, frame.stride), (2, 2, 8));
        assert_eq!(frame.pixel(0, 0), [0, 1, 255, 255]);
        assert_eq!(frame.pixel(1, 1), [0, 1, 255, 255]);
    }

    #[test]
    fn nv12_respects_strides() {
        // 2x2 red block in padded planes: y_stride 4, uv_stride 4 (2 pad bytes).
        let y = [82u8, 82, 0, 0, 82, 82, 0, 0];
        let uv = [90u8, 240, 9, 9];
        let frame = nv12_to_bgra(&y, &uv, 2, 2, 4, 4);
        assert_eq!(frame.pixel(0, 0), [0, 1, 255, 255]);
        assert_eq!(frame.pixel(1, 1), [0, 1, 255, 255]);
    }

    #[test]
    fn nv12_matches_i420_for_same_planes() {
        let y = [16u8, 235, 120, 200, 50, 90, 180, 30, 60, 150, 210, 100, 20, 240, 70, 140];
        let u = [128u8, 80, 200, 30];
        let v = [128u8, 240, 20, 180];
        let w = 4usize;
        let h = 4usize;
        let i420 = i420_to_bgra(&y, &u, &v, w, h, w, w / 2);
        let mut uv = Vec::with_capacity(u.len() * 2);
        for (&uu, &vv) in u.iter().zip(v.iter()) {
            uv.push(uu);
            uv.push(vv);
        }
        let nv12 = nv12_to_bgra(&y, &uv, w, h, w, w);
        assert_eq!(i420, nv12);
    }
}
