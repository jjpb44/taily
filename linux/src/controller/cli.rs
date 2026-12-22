//! `taily` CLI: controller subcommands.
//!
//! ```text
//! taily watch <url> [--fps N] [--codec h264|h265] [--headless]
//! taily devices
//! taily keys
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use serde::Deserialize;

use taily_linux::controller::watch;

fn usage() -> &'static str {
    "usage:\n  taily watch <url> [--fps N] [--codec h264|h265] [--headless]\n  taily devices\n  taily keys"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprintln!("{}", usage());
        return ExitCode::FAILURE;
    };
    let rest = &args[1..];
    let result = match cmd.as_str() {
        "watch" => watch::cmd_watch(rest),
        "devices" => cmd_devices(),
        "keys" => cmd_keys(),
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown subcommand `{other}`\n{}", usage())),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taily: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "gui")]
fn cmd_keys() -> Result<(), String> {
    print!("{}", taily_linux::controller::input_send::keymap_summary());
    Ok(())
}

#[cfg(not(feature = "gui"))]
fn cmd_keys() -> Result<(), String> {
    Err("`taily keys` needs the gui feature (winit keycodes)".into())
}

#[derive(Debug, Default, Deserialize)]
struct DevicesFile {
    /// Peer addresses/hostnames (phase 2 Tailscale roster).
    #[serde(default)]
    peers: Vec<String>,
}

fn devices_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("taily").join("devices.toml");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".config/taily/devices.toml")
}

fn cmd_devices() -> Result<(), String> {
    let path = devices_path();
    let file: DevicesFile = if path.exists() {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?
    } else {
        DevicesFile::default()
    };
    if file.peers.is_empty() {
        println!("config: {}", path.display());
        println!("no peers configured (Tailscale roster is phase 2)");
    } else {
        for peer in &file.peers {
            println!("{peer}");
        }
    }
    Ok(())
}
