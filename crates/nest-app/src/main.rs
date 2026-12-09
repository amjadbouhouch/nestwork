//! `nestwork-app` (`Nestwork` inside Nestwork.app): the macOS menu bar app (Tauri v2 glue only; logic lives in nest-ui).
//!
//! Startup does no file writes and no network calls until the app really
//! starts: `--help`/`--version` print and exit. `--engine` runs the engine
//! headless for the LaunchAgent (`headless.rs`, S-M4), with no Tauri/AppKit
//! setup at all. Otherwise the single-instance lock is taken
//! (`run/app.lock`; a second launch exits 0 without a second tray icon), and
//! LaunchAgents that name an old exe path are repaired in the background
//! (`agents.rs`).
//!
//! Other OSes build a stub that says "macOS only" and exits 2, with no
//! webview or GTK dependency.

#[cfg(target_os = "macos")]
mod actions;
#[cfg(target_os = "macos")]
mod agents;
#[cfg(target_os = "macos")]
mod commands;
#[cfg(target_os = "macos")]
mod headless;
#[cfg(target_os = "macos")]
mod live;
#[cfg(target_os = "macos")]
mod menu_switch;
#[cfg(target_os = "macos")]
mod privileged;
#[cfg(target_os = "macos")]
mod tray;
#[cfg(target_os = "macos")]
mod windows;

use std::process::ExitCode;

/// Exit codes, same meaning as `nestwork` (AGENTS.md).
mod exit {
    #[cfg(target_os = "macos")]
    pub const FAILURE: u8 = 1;
    pub const USAGE: u8 = 2;
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("Nestwork: the menu bar app is macOS only; use the `nestwork` CLI");
    ExitCode::from(exit::USAGE)
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    match parse_args(std::env::args_os().skip(1)) {
        Mode::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Mode::Version => {
            println!("Nestwork {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Mode::Engine => headless::run(),
        Mode::Usage(msg) => {
            eprintln!("Nestwork: {msg}\n\n{USAGE}");
            ExitCode::from(exit::USAGE)
        }
        Mode::App => run_app(),
    }
}

#[cfg(target_os = "macos")]
const USAGE: &str = "\
Usage: Nestwork [--help | --version | --engine]

Starts the Nestwork menu bar app (one per user; a second start exits).

  --engine   run the Nestwork engine in the foreground, without the menu
             (what the engine LaunchAgent runs; SIGTERM stops it)
";

/// What the command line asks for.
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    App,
    Help,
    Version,
    /// Run the engine headless (the engine LaunchAgent).
    Engine,
    Usage(String),
}

#[cfg(target_os = "macos")]
fn parse_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Mode {
    let mut mode = Mode::App;
    for arg in args {
        let next = match arg.to_str() {
            Some("-h" | "--help") => Mode::Help,
            Some("-V" | "--version") => Mode::Version,
            Some("--engine") => Mode::Engine,
            // Old macOS passed a process serial number when launched from Finder.
            Some(a) if a.starts_with("-psn_") => continue,
            _ => return Mode::Usage(format!("unexpected argument {arg:?}")),
        };
        if mode != Mode::App {
            return Mode::Usage("give at most one option".into());
        }
        mode = next;
    }
    mode
}

#[cfg(target_os = "macos")]
fn run_app() -> ExitCode {
    let paths = match nest_core::Paths::from_env() {
        Ok(paths) => paths,
        Err(e) => {
            eprintln!("Nestwork: {e}");
            return ExitCode::from(exit::FAILURE);
        }
    };
    let lock = match nest_core::control::server::AppLock::try_acquire(&paths) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            eprintln!("Nestwork is already running");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("Nestwork: {e}");
            return ExitCode::from(exit::FAILURE);
        }
    };

    agents::repair_in_background();

    let app = match tauri::Builder::default()
        .invoke_handler(commands::handler())
        .setup(move |app| {
            // No Dock icon, also for `cargo run` (no bundle): LSUIElement in Info.plist
            // covers the built .app.
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            tray::create(app.handle(), &paths)?;
            Ok(())
        })
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(e) => {
            eprintln!("Nestwork: cannot start the app: {e}");
            return ExitCode::from(exit::FAILURE);
        }
    };
    app.run(move |_app, event| {
        // Keep the lock for the life of the process (the event loop never returns
        // on macOS; the OS drops the lock at exit).
        let _keep = &lock;
        if let tauri::RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            // Closing the last window must not quit a menu bar app; only
            // "Quit Nestwork" (an explicit exit code) does.
            api.prevent_exit();
        }
    });
    ExitCode::SUCCESS
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Mode {
        parse_args(args.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn no_args_starts_the_app() {
        assert_eq!(parse(&[]), Mode::App);
        assert_eq!(parse(&["-psn_0_12345"]), Mode::App);
    }

    #[test]
    fn options_are_recognized() {
        assert_eq!(parse(&["--help"]), Mode::Help);
        assert_eq!(parse(&["-h"]), Mode::Help);
        assert_eq!(parse(&["--version"]), Mode::Version);
        assert_eq!(parse(&["-V"]), Mode::Version);
        assert_eq!(parse(&["--engine"]), Mode::Engine);
    }

    #[test]
    fn unknown_or_extra_arguments_are_usage_errors() {
        assert!(matches!(parse(&["--bogus"]), Mode::Usage(_)));
        assert!(matches!(parse(&["start"]), Mode::Usage(_)));
        assert!(matches!(parse(&["--help", "--engine"]), Mode::Usage(_)));
    }
}
