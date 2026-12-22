//! `~/.config/taily/host.toml` configuration for `taily-hostd`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct HostConfig {
    /// HTTP bind address for signaling. Default `0.0.0.0`.
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Plain HTTP port. Tailscale serve / Caddy adds TLS in front later.
    #[serde(default = "default_port")]
    pub port: u16,
    /// Access token for `/api/auth` and `/api/offer`. Empty disables auth (dev).
    #[serde(default)]
    pub token: String,
    /// Target capture/encode frame rate.
    #[serde(default = "default_fps")]
    pub fps: u32,
    /// `h264` (H.265 is negotiated by core but not encoded yet).
    #[serde(default = "default_codec")]
    pub codec: String,
    /// Target video bitrate in kbps.
    #[serde(default = "default_bitrate_kbps")]
    pub bitrate_kbps: u32,
}

fn default_bind() -> String {
    "0.0.0.0".to_string()
}
fn default_port() -> u16 {
    8443
}
fn default_fps() -> u32 {
    30
}
fn default_codec() -> String {
    "h264".to_string()
}
fn default_bitrate_kbps() -> u32 {
    4_000
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            port: default_port(),
            token: String::new(),
            fps: default_fps(),
            codec: default_codec(),
            bitrate_kbps: default_bitrate_kbps(),
        }
    }
}

impl HostConfig {
    /// Default config path: `$XDG_CONFIG_HOME/taily/host.toml` or
    /// `~/.config/taily/host.toml`.
    pub fn default_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return Some(PathBuf::from(xdg).join("taily").join("host.toml"));
        }
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/taily/host.toml"))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
    }

    /// Load the default path; a missing file yields [`HostConfig::default`].
    pub fn load_default() -> Result<Self, String> {
        match Self::default_path() {
            Some(p) if p.exists() => Self::load(&p),
            _ => Ok(Self::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_toml() {
        let cfg: HostConfig = toml::from_str(
            r#"
            bind = "127.0.0.1"
            port = 9000
            token = "sekrit"
            fps = 60
            codec = "h264"
            bitrate_kbps = 8000
            "#,
        )
        .expect("parse");
        assert_eq!(cfg.bind, "127.0.0.1");
        assert_eq!(cfg.port, 9000);
        assert_eq!(cfg.token, "sekrit");
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.bitrate_kbps, 8000);
    }

    #[test]
    fn defaults_fill_missing_fields() {
        let cfg: HostConfig = toml::from_str("port = 1234").expect("parse");
        assert_eq!(cfg.port, 1234);
        assert_eq!(cfg.bind, "0.0.0.0");
        assert_eq!(cfg.fps, 30);
        assert_eq!(cfg.codec, "h264");
        assert_eq!(cfg.token, "");
    }
}
