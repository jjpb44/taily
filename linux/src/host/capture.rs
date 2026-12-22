//! Screen capture sources.
//!
//! X11 is the working MVP path (`x11rb` + `XGetImage`/`XShmGetImage`); the
//! Wayland path is a trait-compatible stub returning
//! [`CaptureError::NotImplemented`] until the PipeWire/portal milestone.

use thiserror::Error;

pub use crate::frame::Frame;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("capture not implemented for this backend")]
    NotImplemented,
    #[error("capture unsupported: {0}")]
    Unsupported(String),
    #[error("x11 capture: {0}")]
    X11(String),
    #[error("capture io: {0}")]
    Io(String),
}

/// A source of frames; capture threads call [`FrameSource::capture`] at the
/// configured fps.
pub trait FrameSource: Send {
    fn capture(&mut self) -> Result<Frame, CaptureError>;
}

/// Open the default source for the current session (`DISPLAY` set -> X11,
/// otherwise Wayland stub).
pub fn open_default() -> Result<Box<dyn FrameSource>, CaptureError> {
    #[cfg(feature = "x11")]
    if std::env::var_os("DISPLAY").is_some() {
        return Ok(Box::new(x11::X11Capture::new()?));
    }
    Ok(Box::new(wayland::WaylandCapture::new()))
}

/// Wayland capture placeholder (P2a). PipeWire (`pipewire-rs`) or the
/// xdg-desktop-portal ScreenCast DBus API arrives in a later step; the dev
/// machine has no `pipewire-0.3` pkg-config, so this is deliberately a stub.
pub mod wayland {
    use super::{CaptureError, Frame, FrameSource};

    #[derive(Debug, Default)]
    pub struct WaylandCapture;

    impl WaylandCapture {
        pub fn new() -> Self {
            Self
        }
    }

    impl FrameSource for WaylandCapture {
        fn capture(&mut self) -> Result<Frame, CaptureError> {
            Err(CaptureError::NotImplemented)
        }
    }
}

#[cfg(feature = "x11")]
pub use x11::X11Capture;

#[cfg(feature = "x11")]
pub mod x11 {
    use std::os::fd::AsRawFd;

    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::image::Image;
    use x11rb::protocol::shm::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::{ImageFormat, Window};
    use x11rb::rust_connection::RustConnection;

    use super::{CaptureError, Frame, FrameSource};

    fn x11_err<E: std::fmt::Display>(e: E) -> CaptureError {
        CaptureError::X11(e.to_string())
    }

    /// Pixel format info copied out of the X setup so `capture` does not hold
    /// borrows into the connection's setup.
    #[derive(Debug, Clone, Copy)]
    struct PixelFormat {
        bpp: u8,
        scanline_pad: u8,
        lsb_first: bool,
        red_mask: u32,
        green_mask: u32,
        blue_mask: u32,
    }

    impl PixelFormat {
        fn stride(&self, width: u32) -> usize {
            let bits = width as usize * self.bpp as usize;
            let pad = self.scanline_pad.max(8) as usize;
            let aligned = (bits + pad - 1) / pad * pad;
            aligned / 8
        }
    }

    /// Convert raw ZPixmap bytes to tightly packed BGRA.
    fn raw_to_bgra(
        src: &[u8],
        width: u32,
        height: u32,
        stride: usize,
        fmt: &PixelFormat,
    ) -> Result<Vec<u8>, CaptureError> {
        let row_bytes = fmt.stride(width);
        if src.len() < row_bytes * height as usize || stride < row_bytes {
            return Err(CaptureError::Unsupported(format!(
                "short X11 image: {} bytes, need {}",
                src.len(),
                row_bytes * height as usize
            )));
        }
        let bpp = fmt.bpp;
        if !matches!(bpp, 16 | 24 | 32) {
            return Err(CaptureError::Unsupported(format!(
                "unsupported X11 bits-per-pixel {bpp}"
            )));
        }
        let mut out = vec![0u8; (width * height * 4) as usize];
        for y in 0..height as usize {
            let srow = &src[y * stride..y * stride + row_bytes];
            let drow = &mut out[y * width as usize * 4..(y + 1) * width as usize * 4];
            for x in 0..width as usize {
                let pixel: u32 = match bpp {
                    32 => {
                        let p = &srow[x * 4..x * 4 + 4];
                        if fmt.lsb_first {
                            u32::from_le_bytes([p[0], p[1], p[2], p[3]])
                        } else {
                            u32::from_be_bytes([p[0], p[1], p[2], p[3]])
                        }
                    }
                    24 => {
                        let p = &srow[x * 3..x * 3 + 3];
                        if fmt.lsb_first {
                            p[0] as u32 | (p[1] as u32) << 8 | (p[2] as u32) << 16
                        } else {
                            p[2] as u32 | (p[1] as u32) << 8 | (p[0] as u32) << 16
                        }
                    }
                    16 => {
                        let p = &srow[x * 2..x * 2 + 2];
                        if fmt.lsb_first {
                            u16::from_le_bytes([p[0], p[1]]) as u32
                        } else {
                            u16::from_be_bytes([p[0], p[1]]) as u32
                        }
                    }
                    _ => unreachable!(),
                };
                let d = &mut drow[x * 4..x * 4 + 4];
                d[0] = channel_to_u8(pixel, fmt.blue_mask);
                d[1] = channel_to_u8(pixel, fmt.green_mask);
                d[2] = channel_to_u8(pixel, fmt.red_mask);
                d[3] = 0xff;
            }
        }
        Ok(out)
    }

    fn channel_to_u8(pixel: u32, mask: u32) -> u8 {
        if mask == 0 {
            return 0;
        }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        let c = (pixel & mask) >> shift;
        ((c * 255 + max / 2) / max) as u8
    }

    struct ShmBuffer {
        seg: shm::Seg,
        ptr: *mut u8,
        size: usize,
    }

    // The mmap pointer is owned exclusively by the X11Capture and only
    // dereferenced on whichever thread owns it; moving the capture to the
    // capture thread is safe.
    unsafe impl Send for ShmBuffer {}

    /// X11 full-screen capture. Uses XShm when the extension and a shared
    /// segment can be set up, otherwise falls back to plain `GetImage`.
    pub struct X11Capture {
        conn: RustConnection,
        root: Window,
        width: u16,
        height: u16,
        fmt: PixelFormat,
        stride: usize,
        shm: Option<ShmBuffer>,
    }

    impl X11Capture {
        pub fn new() -> Result<Self, CaptureError> {
            let (conn, screen_num) = x11rb::connect(None).map_err(x11_err)?;
            let setup = conn.setup();
            let screen = &setup.roots[screen_num];
            let root = screen.root;
            let width = screen.width_in_pixels;
            let height = screen.height_in_pixels;
            let depth = screen.root_depth;
            let fmt = setup
                .pixmap_formats
                .iter()
                .find(|f| f.depth == depth)
                .map(|f| {
                    let (red_mask, green_mask, blue_mask) = find_masks(screen, depth).unwrap_or((0xff0000, 0x00ff00, 0x0000ff));
                    PixelFormat {
                        bpp: f.bits_per_pixel,
                        scanline_pad: f.scanline_pad,
                        lsb_first: matches!(
                            setup.image_byte_order,
                            x11rb::protocol::xproto::ImageOrder::LSB_FIRST
                        ),
                        red_mask,
                        green_mask,
                        blue_mask,
                    }
                })
                .ok_or_else(|| {
                    CaptureError::Unsupported(format!("no X11 pixmap format for depth {depth}"))
                })?;
            let stride = fmt.stride(width as u32);
            let shm = ShmBuffer::new(&conn, width as u32, height as u32, stride).ok();
            Ok(Self {
                conn,
                root,
                width,
                height,
                fmt,
                stride,
                shm,
            })
        }

        pub fn dimensions(&self) -> (u32, u32) {
            (self.width as u32, self.height as u32)
        }

        pub fn uses_shm(&self) -> bool {
            self.shm.is_some()
        }

        fn capture_shm(&mut self) -> Result<Frame, CaptureError> {
            let shm = self.shm.as_ref().expect("shm present");
            // Rebind fields to avoid borrowing self across the call.
            let width = self.width;
            let height = self.height;
            let root = self.root;
            let stride = self.stride;
            let fmt = self.fmt;
            let conn = &self.conn;
            conn.shm_get_image(
                root,
                0,
                0,
                width,
                height,
                u32::MAX,
                u8::from(ImageFormat::Z_PIXMAP),
                shm.seg,
                0,
            )
            .map_err(x11_err)?
            .reply()
            .map_err(x11_err)?;
            let raw = unsafe { std::slice::from_raw_parts(shm.ptr, shm.size) };
            let bgra = raw_to_bgra(raw, width as u32, height as u32, stride, &fmt)?;
            Ok(Frame {
                bgra,
                width: width as u32,
                height: height as u32,
                stride: width as u32 * 4,
                keyframe_hint: false,
            })
        }

        fn capture_get_image(&self) -> Result<Frame, CaptureError> {
            let (image, _visual) =
                Image::get(&self.conn, self.root, 0, 0, self.width, self.height)
                    .map_err(x11_err)?;
            let raw = image.data();
            let bgra = raw_to_bgra(
                raw,
                self.width as u32,
                self.height as u32,
                self.stride,
                &self.fmt,
            )?;
            Ok(Frame {
                bgra,
                width: self.width as u32,
                height: self.height as u32,
                stride: self.width as u32 * 4,
                keyframe_hint: false,
            })
        }
    }

    impl FrameSource for X11Capture {
        fn capture(&mut self) -> Result<Frame, CaptureError> {
            if self.shm.is_some() {
                match self.capture_shm() {
                    Ok(f) => return Ok(f),
                    Err(_) => self.shm = None, // fall back permanently
                }
            }
            self.capture_get_image()
        }
    }

    impl Drop for X11Capture {
        fn drop(&mut self) {
            if let Some(shm) = self.shm.take() {
                let _ = self.conn.shm_detach(shm.seg);
                let _ = self.conn.flush();
                unsafe {
                    libc::munmap(shm.ptr as *mut libc::c_void, shm.size);
                }
            }
        }
    }

    impl ShmBuffer {
        fn new(
            conn: &RustConnection,
            width: u32,
            height: u32,
            stride: usize,
        ) -> Result<Self, CaptureError> {
            if conn.extension_information(shm::X11_EXTENSION_NAME).map_err(x11_err)?.is_none() {
                return Err(CaptureError::Unsupported("XShm extension missing".into()));
            }
            let size = stride * height as usize;
            let seg: shm::Seg = conn.generate_id().map_err(x11_err)?;
            let reply = conn
                .shm_create_segment(seg, size as u32, false)
                .map_err(x11_err)?
                .reply()
                .map_err(x11_err)?;
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    reply.shm_fd.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                let _ = conn.shm_detach(seg);
                return Err(CaptureError::Io("mmap of XShm fd failed".into()));
            }
            let _ = width;
            Ok(Self {
                seg,
                ptr: ptr as *mut u8,
                size,
            })
        }
    }

    fn find_masks(
        screen: &x11rb::protocol::xproto::Screen,
        depth: u8,
    ) -> Option<(u32, u32, u32)> {
        for d in &screen.allowed_depths {
            if d.depth != depth {
                continue;
            }
            for v in &d.visuals {
                if v.visual_id == screen.root_visual {
                    return Some((v.red_mask, v.green_mask, v.blue_mask));
                }
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        #[ignore = "requires a running X11 server ($DISPLAY)"]
        fn x11_capture_smoke_frame() {
            let mut cap = X11Capture::new().expect("x11 connect");
            let (w, h) = cap.dimensions();
            assert!(w > 0 && h > 0);
            let frame = cap.capture().expect("capture");
            assert_eq!(frame.width, w);
            assert_eq!(frame.height, h);
            assert_eq!(frame.stride, w * 4);
            assert_eq!(frame.bgra.len(), (w * h * 4) as usize);
            // Alpha is always normalised to 0xff by raw_to_bgra.
            assert!(frame.bgra.chunks_exact(4).all(|p| p[3] == 0xff));
        }

        fn fmt32() -> PixelFormat {
            PixelFormat {
                bpp: 32,
                scanline_pad: 32,
                lsb_first: true,
                red_mask: 0x00ff_0000,
                green_mask: 0x0000_ff00,
                blue_mask: 0x0000_00ff,
            }
        }

        #[test]
        fn raw_to_bgra_reorders_32bpp_bgrx() {
            // 2x1 pixels: red (0x00FF0000 LE -> 00 00 FF 00), green (00 FF 00 00)
            let raw = [0x00, 0x00, 0xff, 0x00, 0x00, 0xff, 0x00, 0x00];
            let out = raw_to_bgra(&raw, 2, 1, 8, &fmt32()).unwrap();
            assert_eq!(&out[0..4], &[0, 0, 255, 255]); // BGRA red
            assert_eq!(&out[4..8], &[0, 255, 0, 255]); // BGRA green
        }

        #[test]
        fn raw_to_bgra_rejects_short_buffer() {
            let raw = [0u8; 4];
            assert!(raw_to_bgra(&raw, 2, 1, 8, &fmt32()).is_err());
        }
    }
}
