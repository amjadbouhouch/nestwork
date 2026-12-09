//! Invite window ("Add a device…", S-M7): the window itself and its
//! commands. Invite codes are never logged or put in errors.
//!
//! The logic is `nest_ui::view::invite::InviteService`; each command here
//! passes the calling window's label (every call from another window is
//! refused there, on top of `capabilities/invite.json` granting these
//! commands to the `invite` window only) and the page's arguments, and
//! returns the result. The code lives in the service's session while the
//! window is open; the window's `Destroyed` event drops it.
//!
//! String arguments are capped and checked in nest-ui (`check_arg`); QR and
//! Copy take no argument, so the code never travels from the page back to
//! Rust.

use std::sync::Arc;

use nest_core::clip::ArboardClipboard;
use nest_core::ray::mutate::RayAdmin;
use nest_ui::view::invite::{
    CreatedView, InviteRow, InviteService, NetworkChoice, RevokeView, WINDOW_LABEL,
};
use tauri::{
    AppHandle, Manager, Runtime, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};

/// Tauri state of the invite window.
pub struct Invite(Arc<InviteService>);

impl Invite {
    fn new() -> Self {
        Self(Arc::new(InviteService::new(
            RayAdmin::from_env(),
            Arc::new(ArboardClipboard::new()),
        )))
    }
}

/// Open the invite window, or bring it to the front if it is open.
pub fn open_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(WINDOW_LABEL) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    if app.try_state::<Invite>().is_none() {
        app.manage(Invite::new());
    }
    let svc = app.state::<Invite>().0.clone();
    svc.window_opened();
    let built = WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::App("invite.html".into()))
        .title("Add a device")
        .inner_size(440.0, 600.0)
        .resizable(true)
        .minimizable(false)
        .maximizable(false)
        .center()
        .focused(true)
        .build();
    match built {
        Ok(window) => {
            window.on_window_event(move |event| {
                if matches!(event, WindowEvent::Destroyed) {
                    svc.window_closed();
                }
            });
        }
        Err(e) => {
            svc.window_closed();
            crate::logs::error(format_args!("cannot open the Add a device window: {e}"));
        }
    }
}

#[tauri::command]
pub async fn invite_networks<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, Invite>,
) -> Result<Vec<NetworkChoice>, String> {
    state.0.networks(window.label()).await
}

#[tauri::command]
pub async fn invite_list<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, Invite>,
    network: String,
) -> Result<Vec<InviteRow>, String> {
    state.0.list(window.label(), &network).await
}

#[tauri::command]
pub async fn invite_create<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, Invite>,
    network: String,
    hostname: Option<String>,
) -> Result<CreatedView, String> {
    state
        .0
        .create(window.label(), &network, hostname.as_deref())
        .await
}

#[tauri::command]
pub fn invite_qr<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, Invite>,
) -> Result<String, String> {
    state.0.qr(window.label())
}

#[tauri::command]
pub async fn invite_copy<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, Invite>,
) -> Result<(), String> {
    let svc = state.0.clone();
    let label = window.label().to_owned();
    // arboard blocks: off the runtime threads.
    tauri::async_runtime::spawn_blocking(move || svc.copy(&label))
        .await
        .map_err(|_| "The clipboard could not be written.".to_owned())?
}

#[tauri::command]
pub async fn invite_revoke<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, Invite>,
    network: String,
    id: String,
) -> Result<RevokeView, String> {
    state.0.revoke(window.label(), &network, &id).await
}

#[cfg(test)]
mod tests {
    use nest_core::clip::Clipboard;
    use nest_core::clip::concealed;

    /// What Copy uses on macOS marks the text concealed, so clipboard
    /// managers skip it and Nestwork's own clipboard sync does not send it
    /// (arboard-3.7.0 src/platform/osx.rs:410-420 `exclude_from_history`
    /// writes `org.nspasteboard.ConcealedType`; nest-core clip/concealed.rs
    /// `CONCEALED_TYPES` treats that type as concealed).
    #[test]
    #[ignore = "writes the real system clipboard; run by hand on a desktop session"]
    fn copy_marks_the_pasteboard_concealed() {
        let cb = nest_core::clip::ArboardClipboard::new();
        cb.write("nestwork invite copy test").unwrap();
        assert!(concealed::pasteboard_state().concealed);
        let snap = cb.read().unwrap();
        assert!(snap.concealed);
        assert_eq!(snap.text(), Some("nestwork invite copy test"));
    }
}
