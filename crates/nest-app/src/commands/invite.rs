//! Invite commands of the main window's Add a device page (S-M7's invite
//! window until M-R4). Invite codes are never logged or put in errors.
//!
//! The logic is `nest_ui::view::invite::InviteService`; each command here
//! passes the calling window's label (every call from another window is
//! refused there, on top of `capabilities/main.json` granting these
//! commands to the `main` window only) and the page's arguments, and
//! returns the result. The code lives in the service's session while the
//! page is shown: `main_window` tells it when the page is shown and left
//! (`main_page`), and when the window is destroyed.
//!
//! String arguments are capped and checked in nest-ui (`check_arg`); QR and
//! Copy take no argument, so the code never travels from the page back to
//! Rust.

use std::sync::Arc;

use nest_core::clip::ArboardClipboard;
use nest_core::ray::mutate::RayAdmin;
use nest_ui::view::invite::{CreatedView, InviteRow, InviteService, NetworkChoice, RevokeView};
use tauri::{Runtime, State, WebviewWindow};

/// Tauri state of the invite flow (managed from the start, by
/// `tray::create`).
pub struct Invite(Arc<InviteService>);

impl Invite {
    pub fn new(admin: RayAdmin) -> Self {
        Self(Arc::new(InviteService::new(
            admin,
            Arc::new(ArboardClipboard::new()),
        )))
    }

    /// The Add a device page is shown (`true`) or left, or its window
    /// destroyed (`false`: the code is dropped).
    pub fn page(&self, shown: bool) {
        if shown {
            self.0.page_opened();
        } else {
            self.0.page_closed();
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
