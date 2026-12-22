//! Host configuration passed from Kotlin as JSON.
//!
//! `TailyHost.nativeStart(capsJson)` accepts e.g.
//! `{"port":8080,"token":"s3cret","codec":"hevc","maxFps":30,"maxBitrateMbps":10}`.

use serde::{Deserialize, Serialize};

use taily_core::handshake::{Codec, CodecPref, SessionCaps};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostConfig {
    /// Bind address for the HTTP signalling server (LAN/Tailscale interface).
    pub bind: String,
    /// TCP port; `0` picks an ephemeral port (used by tests).
    pub port: u16,
    /// Shared access token; empty disables auth (dev mode).
    pub token: String,
    /// `"h264"` (default) or `"h265"` / `"hevc"`.
    pub codec: String,
    pub max_fps: u16,
    pub max_bitrate_mbps: u16,
    pub audio: bool,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".into(),
            port: 8080,
            token: String::new(),
            codec: "h264".into(),
            max_fps: 30,
            max_bitrate_mbps: 10,
            audio: false,
        }
    }
}

impl HostConfig {
    pub fn from_json(json: &str) -> Result<Self, String> {
        let cfg: HostConfig =
            serde_json::from_str(json).map_err(|e| format!("invalid host config JSON: {e}"))?;
        if cfg.max_fps == 0 {
            return Err("maxFps must be > 0".into());
        }
        Ok(cfg)
    }

    pub fn codec(&self) -> Codec {
        match self.codec.to_ascii_lowercase().as_str() {
            "h265" | "hevc" => Codec::H265,
            _ => Codec::H264,
        }
    }

    pub fn to_session_caps(&self) -> SessionCaps {
        let codec = self.codec();
        SessionCaps {
            codec: CodecPref {
                codec,
                profile_id: None,
                packetization_mode: if codec == Codec::H264 { Some(1) } else { None },
            },
            audio: self.audio,
            max_fps: self.max_fps,
            max_bitrate_mbps: self.max_bitrate_mbps,
            display_id: 0,
            local_hosts: true,
            local_controls: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_partial_json() {
        let d = HostConfig::default();
        assert_eq!(d.port, 8080);
        assert_eq!(d.codec(), Codec::H264);
        let cfg = HostConfig::from_json(r#"{"port":9090,"codec":"hevc","token":"t"}"#).unwrap();
        assert_eq!(cfg.port, 9090);
        assert_eq!(cfg.codec(), Codec::H265);
        assert_eq!(cfg.max_fps, 30);
        assert_eq!(cfg.token, "t");
        assert!(HostConfig::from_json(r#"{"maxFps":0}"#).is_err());
        assert!(HostConfig::from_json("{not json").is_err());
    }
}
