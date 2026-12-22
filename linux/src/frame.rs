//! Shared frame type for capture, encode, decode and rendering.
//!
//! One BGRA8 frame layout is used end-to-end: host capture produces it,
//! controller decode produces it, and the viewer blits it.

/// One BGRA8 frame, tightly described by `stride`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Pixels in `B, G, R, A` byte order, `stride * height` bytes.
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Bytes per row (`>= width * 4`).
    pub stride: u32,
    /// Hint from the capture source that this frame should be a keyframe.
    pub keyframe_hint: bool,
}

impl Frame {
    /// Upstream pixel at `(x, y)` as `(b, g, r, a)`.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let p = y as usize * self.stride as usize + x as usize * 4;
        [
            self.bgra[p],
            self.bgra[p + 1],
            self.bgra[p + 2],
            self.bgra[p + 3],
        ]
    }

    /// Convert to binary PPM (P6) bytes, useful for headless output.
    pub fn to_ppm(&self) -> Vec<u8> {
        let header = format!("P6\n{} {}\n255\n", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + (self.width * self.height * 3) as usize);
        out.extend_from_slice(header.as_bytes());
        for y in 0..self.height {
            for x in 0..self.width {
                let p = self.pixel(x, y);
                out.extend_from_slice(&[p[2], p[1], p[0]]);
            }
        }
        out
    }
}
