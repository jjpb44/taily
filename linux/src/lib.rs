//! Linux host (desktop-to-desktop MVP) for Taily.
//!
//! Modules:
//! - `host::capture`: X11 screen capture (`x11rb`, XShm with GetImage fallback), Wayland stub
//! - `host::csc`: fixed-point NV12/I420 <-> BGRA BT.601 colour conversion
//! - `host::encode`: software H.264 (`openh264`), VA-API stub behind `vaapi` feature
//! - `controller::decode`: `DecoderFactory` (VA-API via `vaapi` feature, else software H.264)
//! - `host::input_inject`: XTest input injection, Wayland stub
//! - `host::server`: minimal std-only HTTP/1.1 signalling (`/api/auth`, `/api/offer`, `/api/status`)
//! - `host::config`: `~/.config/taily/host.toml`

pub mod controller;
pub mod frame;
pub mod host;
