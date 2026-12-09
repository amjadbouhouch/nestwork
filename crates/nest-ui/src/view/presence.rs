//! How the app shows itself (M-R3): the Dock and Cmd-Tab entry on macOS,
//! what a start opens, and the app menu's texts. Pure; nest-app's
//! `presence.rs` applies it.
//!
//! - **Dock** (macOS): while at least one Nestwork window is open the app is a
//!   regular app ([`Policy::Regular`]: Dock icon, Cmd-Tab, app menu); when the
//!   last one closes it is a menu bar app again ([`Policy::Accessory`]). The
//!   count is taken from Tauri's own window list on every window creation and
//!   destruction ([`open_windows`]), never kept as a running counter.
//! - **Start** ([`LaunchKind`]): a start by hand (Finder, Launchpad,
//!   Spotlight, the Dock, the Start menu, a taskbar pin) opens the main
//!   window; a start by "Open at login" opens nothing. A second start by hand
//!   while the app runs asks the running app to open its main window and
//!   exits (`nest_core::control::server::AppLock::request_open`).

use std::ffi::OsStr;

use crate::agents::Agent;

/// macOS activation policy the app should have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Dock icon, Cmd-Tab entry and the app menu.
    Regular,
    /// Menu bar only (what `LSUIElement` starts the app as).
    Accessory,
}

impl Policy {
    /// The policy for `open` Nestwork windows.
    pub fn for_windows(open: usize) -> Self {
        if open > 0 {
            Policy::Regular
        } else {
            Policy::Accessory
        }
    }

    /// The policy to switch to, `None` when `current` is already right.
    pub fn change(current: Policy, open: usize) -> Option<Policy> {
        let next = Policy::for_windows(open);
        (next != current).then_some(next)
    }
}

/// Windows still open: every label in Tauri's window list except `closing`
/// (the window being destroyed now, in case the list still holds it).
pub fn open_windows<'a>(labels: impl IntoIterator<Item = &'a str>, closing: Option<&str>) -> usize {
    labels
        .into_iter()
        .filter(|label| Some(*label) != closing)
        .count()
}

/// How this app process was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    /// By the user: opens the main window.
    ByHand,
    /// By "Open at login": the menu bar or tray icon only.
    AtLogin,
}

/// The environment variable launchd sets to the job's label for a program it
/// starts from a LaunchAgent.
pub const LAUNCHD_JOB_VAR: &str = "XPC_SERVICE_NAME";

impl LaunchKind {
    /// `autostart_arg`: the command line had `--autostart` (what "Open at
    /// login" passes: the Run value on Windows, the app LaunchAgent on macOS
    /// since M-R3). `launchd_job`: the value of [`LAUNCHD_JOB_VAR`] (macOS;
    /// `None` elsewhere). The app agent's label there is a login start too:
    /// an agent written before M-R3 passes no argument, and the app rewrites
    /// it only after it started (`agents::repair_in_background`).
    pub fn of(autostart_arg: bool, launchd_job: Option<&OsStr>) -> Self {
        let app_agent = launchd_job.is_some_and(|job| job == OsStr::new(Agent::App.label()));
        if autostart_arg || app_agent {
            LaunchKind::AtLogin
        } else {
            LaunchKind::ByHand
        }
    }

    /// The main window opens when the app starts, and a second start while
    /// the app runs asks it to open the main window.
    pub fn opens_main_window(self) -> bool {
        self == LaunchKind::ByHand
    }
}

/// What a second start prints before it exits 0.
pub fn already_running_message(kind: LaunchKind) -> &'static str {
    match kind {
        LaunchKind::ByHand => "Nestwork is already running; asked it to open its window",
        LaunchKind::AtLogin => "Nestwork is already running",
    }
}

/// How often the running app looks for an open request from a second start.
pub const OPEN_REQUEST_POLL: std::time::Duration = std::time::Duration::from_millis(300);

/// Texts of the macOS app menu (shown while the app is [`Policy::Regular`]).
/// Quit does what the tray menu's "Quit Nestwork" does.
pub mod app_menu {
    pub const APP: &str = "Nestwork";
    pub const ABOUT: &str = "About Nestwork";
    pub const HIDE: &str = "Hide Nestwork";
    pub const QUIT: &str = "Quit Nestwork";
    pub const QUIT_ACCEL: &str = "CmdOrCtrl+Q";
    pub const EDIT: &str = "Edit";
    pub const WINDOW: &str = "Window";
    /// Menu item id of Quit: not a tray row id (the tray's click handler sees
    /// every menu's clicks and ignores ids it does not know).
    pub const QUIT_ID: &str = "app-menu-quit";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_open_window_makes_a_regular_app() {
        assert_eq!(Policy::for_windows(0), Policy::Accessory);
        assert_eq!(Policy::for_windows(1), Policy::Regular);
        assert_eq!(Policy::for_windows(5), Policy::Regular);
    }

    #[test]
    fn policy_changes_only_when_needed() {
        assert_eq!(Policy::change(Policy::Accessory, 1), Some(Policy::Regular));
        assert_eq!(Policy::change(Policy::Regular, 2), None);
        assert_eq!(Policy::change(Policy::Regular, 0), Some(Policy::Accessory));
        assert_eq!(Policy::change(Policy::Accessory, 0), None);
    }

    #[test]
    fn the_closing_window_does_not_count() {
        let labels = ["main", "approvals"];
        assert_eq!(open_windows(labels, None), 2);
        assert_eq!(open_windows(labels, Some("approvals")), 1);
        // Tauri removed it already: nothing else is dropped.
        assert_eq!(open_windows(["main"], Some("approvals")), 1);
        assert_eq!(open_windows(["main"], Some("main")), 0);
        assert_eq!(open_windows([], Some("main")), 0);
    }

    #[test]
    fn last_window_closing_goes_back_to_the_menu_bar() {
        let mut policy = Policy::Accessory;
        let mut steps = Vec::new();
        for (labels, closing) in [
            (vec!["main"], None),                      // main opens
            (vec!["main", "approvals"], None),         // approvals opens
            (vec!["main", "approvals"], Some("main")), // main closes
            (vec!["approvals"], Some("approvals")),    // approvals closes
        ] {
            if let Some(next) = Policy::change(policy, open_windows(labels, closing)) {
                policy = next;
                steps.push(next);
            }
        }
        assert_eq!(steps, [Policy::Regular, Policy::Accessory]);
    }

    #[test]
    fn launch_kind_from_argument_and_launchd_job() {
        let label = OsStr::new("app.nestwork.Nestwork.app");
        assert_eq!(LaunchKind::of(false, None), LaunchKind::ByHand);
        assert_eq!(LaunchKind::of(true, None), LaunchKind::AtLogin);
        // An app agent written before M-R3 (no --autostart).
        assert_eq!(LaunchKind::of(false, Some(label)), LaunchKind::AtLogin);
        assert_eq!(LaunchKind::of(true, Some(label)), LaunchKind::AtLogin);
        // Started by Finder or a terminal: another job name.
        for other in [
            "application.app.nestwork.Nestwork.123.456",
            "app.nestwork.Nestwork.engine",
            "app.nestwork.Nestwork.app.extra",
            "0",
            "",
        ] {
            assert_eq!(
                LaunchKind::of(false, Some(OsStr::new(other))),
                LaunchKind::ByHand,
                "{other}"
            );
        }
    }

    #[test]
    fn only_a_start_by_hand_opens_the_window() {
        assert!(LaunchKind::ByHand.opens_main_window());
        assert!(!LaunchKind::AtLogin.opens_main_window());
        assert!(already_running_message(LaunchKind::ByHand).contains("open its window"));
        assert!(!already_running_message(LaunchKind::AtLogin).contains("window"));
    }

    #[test]
    fn quit_id_is_not_a_tray_row() {
        assert_ne!(app_menu::QUIT_ID, "quit");
        assert_eq!(app_menu::QUIT, "Quit Nestwork");
    }
}
