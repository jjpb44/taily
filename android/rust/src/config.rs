//! Host configuration passed from Kotlin as JSON.
//!
//! `TailyHost.nativeStart(capsJson)` accepts e.g.
//! `{"port":8080,"token":"s3cret","codec":"hevc","maxFps":30,"maxBitrateMbps":10}`.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};

use taily_core::handshake::{Codec, CodecPref, SessionCaps};

/// User-facing host version; mirrors `versionName` in `android/app/build.gradle.kts`.
pub const TAILY_VERSION: &str = "0.1.1";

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
    /// Fallback interface list (`localIps` in caps JSON, from Kotlin
    /// `NetworkInterface`); the best usable non-loopback IPv4 is picked.
    pub local_ips: Option<Vec<String>>,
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
            local_ips: None,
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
        let local_ips: Vec<Ipv4Addr> = self
            .local_ips
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(|s| parse_explicit_ipv4(s))
            .collect();
        select_bind_ip_with(
            self.local_ip.as_deref(),
            &local_ips,
            local_ipv4_interfaces(),
        )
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
/// IPv4 wins, else a link-local one, else `None` (any-interface bind — emulator / isolated CI).
pub fn select_bind_ip(
    explicit: Option<&str>,
    interfaces: impl IntoIterator<Item = Ipv4Addr>,
) -> Option<IpAddr> {
    select_bind_ip_with(explicit, &[], interfaces)
}

/// Same as [`select_bind_ip`] plus an explicit fallback interface list
/// (`localIps` from Kotlin `NetworkInterface`): `localIp` wins, then the best
/// usable `localIps` entry, then the `if-addrs` scan.
pub fn select_bind_ip_with(
    explicit: Option<&str>,
    local_ips: &[Ipv4Addr],
    interfaces: impl IntoIterator<Item = Ipv4Addr>,
) -> Option<IpAddr> {
    if let Some(ip) = explicit.and_then(parse_explicit_ipv4) {
        return Some(IpAddr::V4(ip));
    }
    if let Some(ip) = best_usable_ipv4(local_ips.iter().copied()) {
        return Some(IpAddr::V4(ip));
    }
    best_usable_ipv4(interfaces).map(IpAddr::V4)
}

/// Prefer the first non-link-local usable IPv4, else the first link-local one.
fn best_usable_ipv4(interfaces: impl IntoIterator<Item = Ipv4Addr>) -> Option<Ipv4Addr> {
    let mut link_local = None;
    for ip in interfaces {
        if !is_usable_ipv4(ip) {
            continue;
        }
        if !ip.is_link_local() {
            return Some(ip);
        }
        link_local.get_or_insert(ip);
    }
    link_local
}

fn parse_explicit_ipv4(s: &str) -> Option<Ipv4Addr> {
    let ip: Ipv4Addr = s.trim().parse().ok()?;
    (!ip.is_unspecified() && !ip.is_multicast()).then_some(ip)
}

fn is_usable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
}

/// Non-loopback IPv4s found by `if-addrs` (`ifaces` field in `/api/status`).
pub fn local_ipv4_ifaces() -> Vec<String> {
    local_ipv4_interfaces()
        .into_iter()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast())
        .map(|ip| ip.to_string())
        .collect()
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
        // Loopback only (emulator/test) → None keeps the any-interface default.
        assert_eq!(select_bind_ip(None, [Ipv4Addr::new(127, 0, 0, 1)]), None);
    }

    #[test]
    fn bind_ip_keeps_loopback_when_explicit_loopback() {
        let cfg = HostConfig::from_json(r#"{"localIp":"127.0.0.1"}"#).unwrap();
        assert_eq!(cfg.bind_ip(), Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }

    #[test]
    fn local_ips_fallback_picks_best_non_loopback_but_local_ip_wins() {
        let ifaces = [Ipv4Addr::new(169, 254, 1, 2), Ipv4Addr::new(192, 168, 1, 50)];
        let local_ips = [Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 8)];
        // localIps beats if-addrs scan; loopback entry ignored.
        assert_eq!(
            select_bind_ip_with(None, &local_ips, ifaces),
            Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8)))
        );
        // localIp explicit still wins over localIps.
        assert_eq!(
            select_bind_ip_with(Some("127.0.0.1"), &local_ips, ifaces),
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
        );
        // Only loopback localIps → falls through to if-addrs scan.
        assert_eq!(
            select_bind_ip_with(None, &[Ipv4Addr::LOCALHOST], ifaces),
            Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
        );
        // JSON parsing of localIps array.
        let cfg =
            HostConfig::from_json(r#"{"localIps":["0.0.0.0","10.0.0.9","192.168.1.7"]}"#).unwrap();
        assert_eq!(
            cfg.local_ips.as_deref(),
            Some(&["0.0.0.0".to_string(), "10.0.0.9".to_string(), "192.168.1.7".to_string()][..])
        );
    }
}
