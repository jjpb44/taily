//! Host configuration passed from Kotlin as JSON.
//!
//! `TailyHost.nativeStart(capsJson)` accepts e.g.
//! `{"port":8080,"token":"s3cret","codec":"hevc","maxFps":30,"maxBitrateMbps":10}`.

use std::net::{IpAddr, Ipv4Addr};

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
    /// Host interface IPv4 for str0m candidates (`localIp` in caps JSON).
    /// Empty/absent → detect from non-loopback interfaces, else loopback.
    pub local_ip: Option<String>,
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
            local_ip: None,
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

    /// IPv4 address to bind the host UDP socket to (see [`select_bind_ip`]).
    pub fn bind_ip(&self) -> Option<IpAddr> {
        select_bind_ip(self.local_ip.as_deref(), local_ipv4_interfaces())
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

/// Pick the IPv4 address to bind the host UDP socket to.
///
/// An explicit `localIp` (from Kotlin caps JSON) wins if it is a concrete
/// IPv4 (loopback allowed, so tests/callers can force the loopback path).
/// Otherwise scan the machine's interfaces: first non-loopback, non-link-local
/// IPv4 wins, else a link-local one, else `None` (keep loopback default —
/// emulator / isolated CI).
pub fn select_bind_ip(
    explicit: Option<&str>,
    interfaces: impl IntoIterator<Item = Ipv4Addr>,
) -> Option<IpAddr> {
    if let Some(ip) = explicit.and_then(parse_explicit_ipv4) {
        return Some(IpAddr::V4(ip));
    }
    let mut link_local = None;
    for ip in interfaces {
        if !is_usable_ipv4(ip) {
            continue;
        }
        if !ip.is_link_local() {
            return Some(IpAddr::V4(ip));
        }
        link_local.get_or_insert(ip);
    }
    link_local.map(IpAddr::V4)
}

fn parse_explicit_ipv4(s: &str) -> Option<Ipv4Addr> {
    let ip: Ipv4Addr = s.trim().parse().ok()?;
    (!ip.is_unspecified() && !ip.is_multicast()).then_some(ip)
}

fn is_usable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
}

/// All IPv4 addresses currently assigned to local interfaces.
fn local_ipv4_interfaces() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .map(|ifaces| {
            ifaces
                .into_iter()
                .filter_map(|iface| match iface.ip() {
                    IpAddr::V4(ip) => Some(ip),
                    IpAddr::V6(_) => None,
                })
                .collect()
        })
        .unwrap_or_default()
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
        assert_eq!(cfg.local_ip, None);
        let cfg = HostConfig::from_json(r#"{"localIp":"192.168.1.20"}"#).unwrap();
        assert_eq!(cfg.local_ip.as_deref(), Some("192.168.1.20"));
    }

    #[test]
    fn select_bind_ip_prefers_explicit_then_real_interface() {
        let ifaces = [
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 1, 2),
            Ipv4Addr::new(192, 168, 1, 50),
        ];
        // Explicit caps value wins over interface scan (loopback allowed).
        assert_eq!(
            select_bind_ip(Some("10.0.0.7"), ifaces),
            Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7)))
        );
        // 0.0.0.0 / garbage → ignored, scan runs.
        assert_eq!(
            select_bind_ip(Some("0.0.0.0"), ifaces),
            Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
        );
        // Loopback + link-local only → link-local preferred over loopback.
        assert_eq!(
            select_bind_ip(None, [Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(169, 254, 1, 2)]),
            Some(IpAddr::V4(Ipv4Addr::new(169, 254, 1, 2)))
        );
        // Loopback only (emulator/test) → None keeps loopback default.
        assert_eq!(select_bind_ip(None, [Ipv4Addr::new(127, 0, 0, 1)]), None);
    }

    #[test]
    fn bind_ip_keeps_loopback_when_explicit_loopback() {
        let cfg = HostConfig::from_json(r#"{"localIp":"127.0.0.1"}"#).unwrap();
        assert_eq!(cfg.bind_ip(), Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }
}
