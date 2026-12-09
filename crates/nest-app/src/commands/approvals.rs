//! Approvals window (S-M8): the window itself and its three commands. All
//! logic (lists, argument checks, the stale-list re-check, one action at a
//! time) is `nest_ui::view::approvals`; this file is the Tauri glue.
//!
//! The menu row "N waiting for approval…" only opens the window. Approving
//! or denying takes a button on one row plus the page's confirmation, then
//! one of the `approvals_decide_*` commands, which take ids only: a Rayfish
//! short id (exactly 10 hex) or a full engine fingerprint, both checked in
//! Rust before any call. Each command also checks that the calling window is
//! the Approvals window (on top of `capabilities/approvals.json`).

use nest_core::Paths;
use nest_core::control::client::ControlClient;
use nest_core::ray::mutate::RayAdmin;
use nest_ui::view::approvals::{Approvals, ApprovalsPage, Outcome};
use tauri::{AppHandle, Manager, Runtime, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// The window's fixed label (and the only one its commands answer).
pub const LABEL: &str = "approvals";

/// Its page, from `ui/`.
const PAGE: &str = "approvals.html";

/// Open the Approvals window, or bring it to the front when it is open.
/// Reads nothing itself: the page asks for the lists when it loads.
pub fn open_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    if app.try_state::<Approvals>().is_none() {
        let paths = match Paths::from_env() {
            Ok(p) => p,
            Err(e) => {
                crate::logs::error(format_args!("cannot open Approvals: {e}"));
                return;
            }
        };
        app.manage(Approvals::new(
            RayAdmin::from_env(),
            ControlClient::new(&paths),
        ));
    }
    let built = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(PAGE.into()))
        .title("Approvals — Nestwork")
        .inner_size(560.0, 640.0)
        .min_inner_size(420.0, 360.0)
        .resizable(true)
        .focused(true)
        .build();
    match built {
        // A menu bar app is not active when its menu is clicked; bring the
        // new window to the front.
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(e) => crate::logs::error(format_args!("cannot open the Approvals window: {e}")),
    }
}

/// Refuse a call from any window but the Approvals window.
fn check_window(label: &str) -> Result<(), String> {
    if label == LABEL {
        Ok(())
    } else {
        Err("This window may not approve or deny anything.".to_owned())
    }
}

/// Both lists, read now (on open, after each action, on "Refresh").
#[tauri::command]
pub async fn approvals_load<R: Runtime>(
    window: WebviewWindow<R>,
    approvals: State<'_, Approvals>,
) -> Result<ApprovalsPage, String> {
    check_window(window.label())?;
    Ok(approvals.load().await)
}

/// Approve (`approve == true`) or deny the Rayfish join request `id` (its
/// short id, exactly as listed) on `network`.
#[tauri::command]
pub async fn approvals_decide_request<R: Runtime>(
    window: WebviewWindow<R>,
    approvals: State<'_, Approvals>,
    network: String,
    id: String,
    approve: bool,
) -> Result<Outcome, String> {
    check_window(window.label())?;
    Ok(approvals.decide_request(&network, &id, approve).await)
}

/// Approve or deny the pending engine with this full fingerprint.
#[tauri::command]
pub async fn approvals_decide_engine<R: Runtime>(
    window: WebviewWindow<R>,
    approvals: State<'_, Approvals>,
    fingerprint: String,
    approve: bool,
) -> Result<Outcome, String> {
    check_window(window.label())?;
    Ok(approvals.decide_engine(&fingerprint, approve).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPABILITY: &str = include_str!("../../capabilities/approvals.json");
    const BUILD_RS: &str = include_str!("../../build.rs");
    const HTML: &str = include_str!("../../ui/approvals.html");
    const JS: &str = include_str!("../../ui/approvals.js");
    const COMMANDS: [&str; 3] = [
        "approvals_load",
        "approvals_decide_request",
        "approvals_decide_engine",
    ];

    #[test]
    fn only_the_approvals_window_may_call() {
        assert!(check_window("approvals").is_ok());
        for other in [
            "invite",
            "setup",
            "join",
            "main",
            "",
            "approvals2",
            "Approvals",
        ] {
            assert!(check_window(other).is_err(), "{other:?}");
        }
    }

    /// The capability grants exactly our three commands, to our window only.
    #[test]
    fn capability_is_scoped_to_this_window_and_these_commands() {
        let compact: String = CAPABILITY.split_whitespace().collect();
        assert!(
            compact.contains(r#""windows":["approvals"]"#),
            "{CAPABILITY}"
        );
        let list = CAPABILITY
            .split_once(r#""permissions""#)
            .and_then(|(_, rest)| rest.split_once('['))
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| list)
            .expect("permissions list");
        let granted: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let want: Vec<String> = COMMANDS
            .iter()
            .map(|c| format!("allow-{}", c.replace('_', "-")))
            .collect();
        assert_eq!(granted, want, "no other permission, no core:/plugin grants");
        for c in COMMANDS {
            assert!(
                BUILD_RS.contains(&format!("\"{c}\"")),
                "{c} missing from APP_COMMANDS"
            );
        }
    }

    /// Page rules: no inline script or style (CSP `default-src 'self'`), no
    /// remote URL, peer text only through `textContent`.
    #[test]
    fn page_follows_the_webview_rules() {
        assert!(HTML.contains(r#"<script src="approvals.js"></script>"#));
        assert!(!HTML.contains("<script>"), "no inline script");
        assert!(!HTML.contains("<style"), "no inline style");
        assert!(!HTML.contains("style="), "no style attributes");
        assert!(
            !HTML.contains("dev/"),
            "the dev mock is never loaded by the real page"
        );
        for page in [HTML, JS] {
            assert!(
                !page.contains("http:") && !page.contains("https:"),
                "no remote URL"
            );
        }
        for sink in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
        ] {
            assert!(!JS.contains(sink), "{sink}");
        }
        for c in COMMANDS {
            assert!(JS.contains(&format!("'{c}'")), "{c} not used by the page");
        }
    }
}
