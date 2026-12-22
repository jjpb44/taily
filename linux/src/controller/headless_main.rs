//! `taily-hostless`: controller-only binary compiled without the `gui`
//! feature (no winit/softbuffer), so it is small and musl-static friendly.
//! Always runs the `taily watch --headless` path.

use std::process::ExitCode;

fn usage() -> &'static str {
    "usage: taily-hostless <url> [--fps N] [--codec h264|h265]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    match taily_linux::controller::watch::cmd_watch_headless(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taily-hostless: {e}\n{}", usage());
            ExitCode::FAILURE
        }
    }
}
