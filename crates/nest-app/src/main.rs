//! `nestwork-app` (`Nestwork` inside Nestwork.app): the macOS menu bar app and
//! the Windows tray app (Tauri v2 glue only; logic lives in nest-ui).
//!
//! Startup does no file writes and no network calls until the app really
//! starts: `--help`/`--version` print and exit. `--engine` runs the engine
//! headless (`headless.rs`; S-M4: the LaunchAgent on macOS; X-WA1: started
//! by the tray app on Windows), with no Tauri setup at all. Otherwise the
//! single-instance lock is taken (`run/app.lock`; a second launch exits 0
//! without a second tray icon), and autostart entries that name an old exe
//! path are repaired in the background (`agents.rs`: LaunchAgents;
//! `agents_windows.rs`: the Run value). On Windows the app then starts the
//! engine when it does not answer (`engine_host.rs`); `--autostart` is how
//! the Run value starts the app at sign-in. App errors go to stderr and,
//! on Windows, to `app.log` (`logs.rs`).
//!
//! Windows: a GUI-subsystem exe (no console window at sign-in). Output of
//! `--help`/`--version` reaches a pipe or file it is redirected to, not the
//! console it was typed in.
//!
//! Linux builds a stub that says so and exits 2, with no webview or GTK
//! dependency (its app slice is X-LA1).
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(tray_app)]
mod actions;
#[cfg(target_os = "macos")]
mod agents;
#[cfg(windows)]
#[path = "agents_windows.rs"]
mod agents;
#[cfg(tray_app)]
mod commands;
#[cfg(windows)]
mod engine_host;
#[cfg(tray_app)]
mod headless;
#[cfg(tray_app)]
mod live;
#[cfg(tray_app)]
mod logs;
#[cfg(target_os = "macos")]
mod menu_switch;
#[cfg(target_os = "macos")]
mod privileged;
#[cfg(tray_app)]
mod tray;
#[cfg(tray_app)]
mod windows;

use std::process::ExitCode;

/// Exit codes, same meaning as `nestwork` (AGENTS.md).
mod exit {
    #[cfg(tray_app)]
    pub const FAILURE: u8 = 1;
    pub const USAGE: u8 = 2;
}

#[cfg(not(tray_app))]
fn main() -> ExitCode {
    eprintln!("Nestwork: the tray app runs on macOS and Windows only; use the `nestwork` CLI");
    ExitCode::from(exit::USAGE)
}

#[cfg(tray_app)]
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
        #[cfg(windows)]
        Mode::Autostart => run_app(),
    }
}

#[cfg(target_os = "macos")]
const USAGE: &str = "\
Usage: Nestwork [--help | --version | --engine]

Starts the Nestwork menu bar app (one per user; a second start exits).

  --engine   run the Nestwork engine in the foreground, without the menu
             (what the engine LaunchAgent runs; SIGTERM stops it)
";

#[cfg(windows)]
const USAGE: &str = "\
Usage: nestwork-app [--help | --version | --engine | --autostart]

Starts the Nestwork tray app (one per user; a second start exits). The app
starts the Nestwork engine when it does not answer; quitting the app leaves
the engine running.

  --engine      run the Nestwork engine without the tray (what the tray app
                starts); it runs until it is ended (Task Manager, sign-out)
  --autostart   start the tray app (what \"Open at login\" runs at sign-in)
";

/// What the command line asks for.
#[cfg(tray_app)]
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    App,
    /// The tray app, started at sign-in by the Run value.
    #[cfg(windows)]
    Autostart,
    Help,
    Version,
    /// Run the engine headless (macOS: the engine LaunchAgent; Windows:
    /// started by the tray app).
    Engine,
    Usage(String),
}

#[cfg(tray_app)]
fn parse_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Mode {
    let mut mode = Mode::App;
    for arg in args {
        let next = match arg.to_str() {
            Some("-h" | "--help") => Mode::Help,
            Some("-V" | "--version") => Mode::Version,
            Some("--engine") => Mode::Engine,
            #[cfg(windows)]
            Some("--autostart") => Mode::Autostart,
            // Old macOS passed a process serial number when launched from Finder.
            #[cfg(target_os = "macos")]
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

#[cfg(tray_app)]
fn run_app() -> ExitCode {
    let paths = match nest_core::Paths::from_env() {
        Ok(paths) => paths,
        Err(e) => {
            logs::error(e);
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
            logs::error(e);
            return ExitCode::from(exit::FAILURE);
        }
    };

    agents::repair_in_background();

    let app = match tauri::Builder::default()
        .invoke_handler(commands::handler())
        .setup(move |app| {
            // No Dock icon, also for `cargo run` (no bundle): LSUIElement in Info.plist
            // covers the built .app.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            tray::create(app.handle(), &paths)?;
            // Windows: the app hosts the engine (X-WA1).
            #[cfg(windows)]
            engine_host::start(&paths);
            Ok(())
        })
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(e) => {
            logs::error(format_args!("cannot start the app: {e}"));
            return ExitCode::from(exit::FAILURE);
        }
    };
    app.run(move |_app, event| {
        // Keep the lock for the life of the process (the event loop never returns
        // on macOS or Windows; the OS drops the lock at exit).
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

#[cfg(all(test, tray_app))]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Mode {
        parse_args(args.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn no_args_starts_the_app() {
        assert_eq!(parse(&[]), Mode::App);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn finder_process_serial_number_is_ignored() {
        assert_eq!(parse(&["-psn_0_12345"]), Mode::App);
    }

    #[cfg(windows)]
    #[test]
    fn autostart_starts_the_app_on_windows() {
        assert_eq!(parse(&["--autostart"]), Mode::Autostart);
        assert!(matches!(parse(&["-psn_0_12345"]), Mode::Usage(_)));
        assert!(matches!(
            parse(&["--autostart", "--engine"]),
            Mode::Usage(_)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn autostart_is_windows_only() {
        assert!(matches!(parse(&["--autostart"]), Mode::Usage(_)));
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
