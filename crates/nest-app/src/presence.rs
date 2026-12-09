//! How the app shows itself (M-R3; decisions in `nest_ui::view::presence`):
//!
//! - macOS: a Dock icon and Cmd-Tab entry while a Nestwork window is open
//!   ([`sync`], on every page load and window destruction, from Tauri's own
//!   window list), menu bar only again when the last one closes; the app menu
//!   shown meanwhile ([`app_menu`]); a click on the Dock icon or a new open of
//!   Nestwork.app while it runs opens the main window (`RunEvent::Reopen`,
//!   main.rs).
//! - Both: a second start by hand asks this app to open its main window
//!   ([`watch_open_requests`]; the request is an empty file in the private
//!   `run/`, `AppLock::request_open`).

use std::sync::Arc;

use nest_core::control::server::AppLock;
use nest_ui::view::main_window::Page;
use nest_ui::view::presence::OPEN_REQUEST_POLL;
use tauri::{AppHandle, Runtime};

/// Open the main window on `Devices`, or bring it to the front on the page
/// it shows (M-R4: a Dock click or a second start never switches pages, so
/// an invite code shown on the Add a device page stays). Main thread.
/// Nothing without a WebView2 runtime (the menu says it is needed).
pub fn open_main<R: Runtime>(app: &AppHandle<R>) {
    if crate::tray::windows_available(app) {
        crate::commands::main_window::show_window(app, Page::Devices);
    }
}

/// Poll for open requests from a second start, for the life of the app (a
/// thread of its own: one metadata read per [`OPEN_REQUEST_POLL`], off the
/// UI and async threads). Each request opens the main window on the main
/// thread. An error is logged once, then polling goes on.
pub fn watch_open_requests<R: Runtime>(app: AppHandle<R>, lock: Arc<AppLock>) {
    let spawned = std::thread::Builder::new()
        .name("open-requests".into())
        .spawn(move || {
            let mut logged = false;
            loop {
                std::thread::sleep(OPEN_REQUEST_POLL);
                match lock.take_open_request() {
                    Ok(false) => {}
                    Ok(true) => {
                        let handle = app.clone();
                        if app.run_on_main_thread(move || open_main(&handle)).is_err() {
                            // The event loop is gone: the app is quitting.
                            return;
                        }
                    }
                    Err(e) if !logged => {
                        logged = true;
                        crate::logs::error(format_args!("cannot read an open request: {e}"));
                    }
                    Err(_) => {}
                }
            }
        });
    if let Err(e) = spawned {
        crate::logs::error(format_args!("cannot watch for open requests: {e}"));
    }
}

#[cfg(target_os = "macos")]
pub use self::mac::{Presence, app_menu, on_app_menu, sync};

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::Mutex;

    use nest_ui::view::presence::{Policy, app_menu as texts, open_windows};
    use tauri::menu::{AboutMetadata, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tauri::{ActivationPolicy, AppHandle, Manager, Runtime};

    /// The policy last applied. The app starts as `Accessory` (setup sets it;
    /// `LSUIElement` for the bundle).
    pub struct Presence {
        policy: Mutex<Policy>,
    }

    impl Default for Presence {
        fn default() -> Self {
            Self {
                policy: Mutex::new(Policy::Accessory),
            }
        }
    }

    /// Recount the windows (Tauri's list, without `closing`, the window being
    /// destroyed now) and switch the activation policy when it must change.
    /// On the switch to `Regular` the app and its windows come to the front:
    /// a window focused while the app was still `Accessory` would otherwise
    /// sit behind the active app's menu bar.
    pub fn sync<R: Runtime>(app: &AppHandle<R>, closing: Option<&str>) {
        let Some(state) = app.try_state::<Presence>() else {
            return;
        };
        let windows = app.webview_windows();
        let open = open_windows(windows.keys().map(String::as_str), closing);
        let next = {
            let mut policy = state.policy.lock().unwrap_or_else(|e| e.into_inner());
            let Some(next) = Policy::change(*policy, open) else {
                return;
            };
            *policy = next;
            next
        };
        let tauri_policy = match next {
            Policy::Regular => ActivationPolicy::Regular,
            Policy::Accessory => ActivationPolicy::Accessory,
        };
        if let Err(e) = app.set_activation_policy(tauri_policy) {
            // Not applied: the next window change tries again.
            *state.policy.lock().unwrap_or_else(|e| e.into_inner()) = match next {
                Policy::Regular => Policy::Accessory,
                Policy::Accessory => Policy::Regular,
            };
            crate::logs::error(format_args!("cannot change the Dock icon: {e}"));
            return;
        }
        if next == Policy::Regular {
            let _ = app.show();
            for (label, window) in &windows {
                if Some(label.as_str()) != closing {
                    let _ = window.set_focus();
                }
            }
        }
    }

    /// The macOS app menu, shown while the app is `Regular`: Nestwork (About,
    /// Hide, Hide Others, Show All, Quit ⌘Q), Edit (Undo, Redo, Cut, Copy,
    /// Paste, Select All: the windows' text boxes need them for ⌘C/⌘V) and
    /// Window (Minimize, Close Window ⌘W). Quit is our own item so it does
    /// exactly what the tray's "Quit Nestwork" does ([`on_app_menu`]).
    pub fn app_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
        let about = AboutMetadata {
            name: Some(texts::APP.into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            ..Default::default()
        };
        let quit = MenuItem::with_id(
            app,
            texts::QUIT_ID,
            texts::QUIT,
            true,
            Some(texts::QUIT_ACCEL),
        )?;
        let nestwork = Submenu::with_items(
            app,
            texts::APP,
            true,
            &[
                &PredefinedMenuItem::about(app, Some(texts::ABOUT), Some(about))?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::hide(app, Some(texts::HIDE))?,
                &PredefinedMenuItem::hide_others(app, None)?,
                &PredefinedMenuItem::show_all(app, None)?,
                &PredefinedMenuItem::separator(app)?,
                &quit,
            ],
        )?;
        let edit = Submenu::with_items(
            app,
            texts::EDIT,
            true,
            &[
                &PredefinedMenuItem::undo(app, None)?,
                &PredefinedMenuItem::redo(app, None)?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::cut(app, None)?,
                &PredefinedMenuItem::copy(app, None)?,
                &PredefinedMenuItem::paste(app, None)?,
                &PredefinedMenuItem::select_all(app, None)?,
            ],
        )?;
        let window = Submenu::with_items(
            app,
            texts::WINDOW,
            true,
            &[
                &PredefinedMenuItem::minimize(app, None)?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::close_window(app, None)?,
            ],
        )?;
        Menu::with_items(app, &[&nestwork, &edit, &window])
    }

    /// A click in the app menu. Quit: what the tray's "Quit Nestwork" does
    /// (`tray.rs`: `app.exit(0)`; the engine keeps running). Other ids
    /// (the tray's own rows) are the tray's.
    pub fn on_app_menu<R: Runtime>(app: &AppHandle<R>, event: MenuEvent) {
        if event.id().as_ref() == texts::QUIT_ID {
            app.exit(0);
        }
    }
}
