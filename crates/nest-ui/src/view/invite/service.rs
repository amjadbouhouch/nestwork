//! What each invite command of the Add a device page does (S-M7; in the
//! main window since M-R4), without Tauri: nest-app's `commands/invite.rs`
//! passes the calling window's label and the page's arguments here and
//! returns the result as is.
//!
//! Every call first checks that it comes from the main window
//! ([`WINDOW_LABEL`]); the Tauri capability allows these commands only
//! there too. The code is kept in the [`Session`] and never travels back
//! from the page: QR and Copy take no argument.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use nest_core::NestError;
use nest_core::clip::Clipboard;
use nest_core::ray::mutate::RayAdmin;

use super::{
    CreatedView, InviteRow, NetworkChoice, RevokeView, Session, WINDOW_LABEL, check_invite_id,
    clean_error, create_options, invite_rows, network_choices, not_coordinator_message,
    pick_network, span,
};
use crate::view::{InFlight, Platform};

/// The invite commands and state. One per app; nest-app keeps it in Tauri
/// state and tells it when the Add a device page is shown and left (the
/// window's `Destroyed` event counts as leaving).
pub struct InviteService {
    admin: RayAdmin,
    clipboard: Arc<dyn Clipboard>,
    session: Mutex<Session>,
    creating: InFlight,
    revoking: InFlight,
}

impl std::fmt::Debug for InviteService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InviteService")
            .field("session", &*self.session())
            .finish_non_exhaustive()
    }
}

/// The refusal for a call from any other window.
pub const WRONG_WINDOW: &str =
    "This action is only available on the Add a device page of the Nestwork window.";

impl InviteService {
    /// `clipboard` must mark what it writes as concealed (the system
    /// clipboard: `nest_core::clip::ArboardClipboard`).
    pub fn new(admin: RayAdmin, clipboard: Arc<dyn Clipboard>) -> Self {
        Self {
            admin,
            clipboard,
            session: Mutex::new(Session::new()),
            creating: InFlight::new(),
            revoking: InFlight::new(),
        }
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The Add a device page is shown. Nothing changes when it already was
    /// (the menu asked for the page it shows), so its code stays.
    pub fn page_opened(&self) {
        let mut s = self.session();
        if !s.is_open() {
            s.opened();
        }
    }

    /// The page was left, or its window destroyed: the code is dropped.
    pub fn page_closed(&self) {
        self.session().closed();
    }

    /// Calls from any window but the main window are refused.
    pub fn check_window(label: &str) -> Result<(), String> {
        if label == WINDOW_LABEL {
            Ok(())
        } else {
            Err(WRONG_WINDOW.to_owned())
        }
    }

    /// One clean line for `e`, without the shown code.
    fn error(&self, e: &NestError) -> String {
        clean_error(&e.to_string(), self.session().code())
    }

    /// The picker: every active network, coordinators first.
    pub async fn networks(&self, label: &str) -> Result<Vec<NetworkChoice>, String> {
        Self::check_window(label)?;
        let o = self
            .admin
            .client()
            .overview()
            .await
            .map_err(|e| self.error(&e))?;
        Ok(network_choices(&o, Platform::current()))
    }

    /// The single-use invites of `network` (empty when this computer is not its
    /// coordinator: Rayfish lists invites only for coordinators).
    pub async fn list(&self, label: &str, network: &str) -> Result<Vec<InviteRow>, String> {
        Self::check_window(label)?;
        let choices = self.networks(label).await?;
        let choice = pick_network(&choices, network, Platform::current())?;
        if !choice.coordinator {
            return Ok(Vec::new());
        }
        let entries = self
            .admin
            .invite_list(&choice.name)
            .await
            .map_err(|e| self.error(&e))?;
        let current = {
            let s = self.session();
            s.shown_invite()
                .filter(|(n, _)| *n == choice.name)
                .map(|(_, id)| id.to_owned())
        };
        Ok(invite_rows(&entries, now_secs(), current.as_deref()))
    }

    /// Mint a single-use, 24 h invite on `network` and return its code to
    /// the page; it replaces the code shown before. A second call while one runs is refused, so a
    /// double click mints one invite.
    pub async fn create(
        &self,
        label: &str,
        network: &str,
        hostname: Option<&str>,
    ) -> Result<CreatedView, String> {
        Self::check_window(label)?;
        let opts = create_options(hostname)?;
        let ticket = self
            .session()
            .ticket()
            .ok_or("The Add a device page is not open.")?;
        let Some(_slot) = self.creating.try_start() else {
            return Err("An invite is already being created.".into());
        };
        let choices = self.networks(label).await?;
        let choice = pick_network(&choices, network, Platform::current())?;
        if !choice.coordinator {
            return Err(not_coordinator_message(choice, Platform::current()));
        }
        let created = self
            .admin
            .invite_create(&choice.name, opts)
            .await
            .map_err(|e| self.error(&e))?;
        let view = CreatedView {
            network: choice.name.clone(),
            id: created.id.clone(),
            code: created.code.clone(),
            expires: span(created.expires_secs),
            hostname: created.hostname.clone(),
        };
        if !self
            .session()
            .store(ticket, &choice.name, &created.id, created.code)
        {
            return Err(
                "The Add a device page was closed before the invite was ready. \
                        It is listed there with Revoke."
                    .into(),
            );
        }
        Ok(view)
    }

    /// The shown code as a QR code (SVG text; the code is not in it).
    pub fn qr(&self, label: &str) -> Result<String, String> {
        Self::check_window(label)?;
        let s = self.session();
        let code = s.code().ok_or("There is no invite code to show.")?;
        crate::qr::svg(code).map_err(|e| e.to_string())
    }

    /// Put the shown code on the clipboard, marked concealed. Blocking
    /// (clipboard); run it off the async runtime.
    pub fn copy(&self, label: &str) -> Result<(), String> {
        Self::check_window(label)?;
        let code = self
            .session()
            .code()
            .map(str::to_owned)
            .ok_or("There is no invite code to copy.")?;
        self.clipboard
            .write(&code)
            .map_err(|_| "The clipboard could not be written.".to_owned())
    }

    /// Revoke invite `id` on `network`; forgets the shown code if it was
    /// that invite. An invite used meanwhile comes back as Rayfish's error.
    pub async fn revoke(&self, label: &str, network: &str, id: &str) -> Result<RevokeView, String> {
        Self::check_window(label)?;
        let id = check_invite_id(id)?;
        let Some(_slot) = self.revoking.try_start() else {
            return Err("A revoke is already running.".into());
        };
        let choices = self.networks(label).await?;
        let choice = pick_network(&choices, network, Platform::current())?;
        if !choice.coordinator {
            return Err(not_coordinator_message(choice, Platform::current()));
        }
        let outcome = self
            .admin
            .invite_revoke(&choice.name, id)
            .await
            .map_err(|e| self.error(&e))?;
        let view = RevokeView::of(&outcome);
        self.session().forget(&choice.name, &view.id);
        Ok(view)
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// Unix only until the Windows app slices (plan-xplat X-WA*): these tests use
// the fake Rayfish daemon (a Unix socket) or macOS paths and tools.
#[cfg(all(test, unix))]
mod tests;
