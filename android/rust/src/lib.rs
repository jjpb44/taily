//! Taily Android host core (Rust half of the Android peer).
//!
//! The Kotlin shell handles MediaProjection capture + MediaCodec encoding and
//! input injection; this crate owns the str0m host session and the HTTP
//! signalling server (shared with the Linux host via `taily_core::http_server`).
//!
//! - [`config`]: JSON caps/config passed from `TailyHost.nativeStart`
//! - [`engine`]: sans-JNI host engine (sessions, frame push, input callback)
//! - [`runtime`]: engine + HTTP server + driver thread
//! - [`jni_bridge`]: the single JNI `unsafe` boundary (`net.taily.TailyHost`)

pub mod config;
pub mod engine;
pub mod runtime;

pub mod jni_bridge;

pub use config::HostConfig;
pub use config::TAILY_VERSION;
pub use engine::{Engine, InputCallback};
pub use runtime::HostRuntime;
