//! What the menu's clicks do, apart from rendering (S-M5): the Connected
//! toggle (`Up`/`Down` through `RayAdmin`, in-process, one at a time),
//! "Open at login" (S-M4's app LaunchAgent on macOS; the Run value on
//! Windows, `agents_windows.rs`) and copying a name or address to the
//! clipboard.

use nest_core::NestError;
use nest_core::ray::model::clean_message;
use nest_core::ray::mutate::RayAdmin;
use nest_ui::view::{InFlight, InFlightGuard};

use crate::agents::{Agents, current_exe};

/// How a toggle ended, for the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleOutcome {
    /// Rayfish took it; the next engine/Rayfish reading shows the new state.
    Done,
    /// Rayfish.app runs the network and refused: the menu switches to its
    /// app-mode state (no error popup).
    AppMode,
    /// Failed with this message (cleaned, one line).
    Failed(String),
}

impl ToggleOutcome {
    pub fn of(result: nest_core::Result<String>) -> Self {
        match result {
            Ok(_) => ToggleOutcome::Done,
            Err(NestError::RayManagedByApp) => ToggleOutcome::AppMode,
            Err(e) => ToggleOutcome::Failed(clean_message(&e.to_string())),
        }
    }
}

/// Take the toggle's slot, or `None` when an `Up`/`Down` already runs (a
/// double click). Called on the click itself so the second click of a pair
/// is dropped before anything is spawned.
pub fn begin_toggle(guard: &InFlight) -> Option<InFlightGuard> {
    guard.try_start()
}

/// Send `Up` (`up == true`) or `Down`, holding `slot` until Rayfish answers
/// (or `RayAdmin`'s own timeout, 15 s, passes).
pub async fn run_toggle(admin: &RayAdmin, slot: InFlightGuard, up: bool) -> ToggleOutcome {
    let result = if up {
        admin.up().await
    } else {
        admin.down().await
    };
    drop(slot);
    ToggleOutcome::of(result)
}

/// "Open at login" now (S-M4's app LaunchAgent exists), or `None` when it
/// cannot be read. File reads only; on a blocking thread.
pub async fn read_open_at_login() -> Option<bool> {
    tokio::task::spawn_blocking(|| {
        Agents::for_user()
            .and_then(|a| a.open_at_login())
            .map_err(|e| crate::logs::error(format_args!("cannot read Open at login: {e}")))
            .ok()
    })
    .await
    .ok()
    .flatten()
}

/// Turn "Open at login" on or off (S-M4: writes or removes the app
/// LaunchAgent for this executable, no `launchctl`; Windows: the Run
/// value). Errors as one clean line; on a blocking thread.
pub async fn set_open_at_login(on: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let exe = current_exe().map_err(|e| format!("cannot find this app: {e}"))?;
        Agents::for_user()
            .and_then(|a| a.set_open_at_login(on, &exe))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "the change did not finish".to_owned())?
    .map_err(|e| clean_message(&e))
}

/// Put exactly `text` on the clipboard as plain text (a mesh name or
/// address is not a secret: no concealed marker, so clipboard managers and
/// Nestwork's own sync treat it like any copy). Runs arboard on a blocking
/// thread. Errors carry only a fixed description, never `text`.
pub async fn copy_text(text: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        arboard::Clipboard::new()
            .and_then(|mut cb| cb.set_text(text))
            .map_err(|_| "the clipboard could not be written".to_owned())
    })
    .await
    .map_err(|_| "the clipboard could not be written".to_owned())?
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nest_core::ray::RayClient;
    use nest_core::ray::mutate::SocketOwner;
    use nest_testkit::fake_ray::{FakeRay, FakeStatus, Kind, RayMessage, Reply};

    use super::*;

    fn admin(ray: &FakeRay) -> RayAdmin {
        RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
    }

    fn fake(active: bool) -> FakeRay {
        let ray = FakeRay::start();
        ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
        ray.set_active(active);
        ray
    }

    /// Two clicks while the first `Up` is still in flight: one `Up` reaches
    /// Rayfish. The fake holds its answer 300 ms so the clicks overlap.
    #[tokio::test]
    async fn double_click_sends_one_up() {
        let ray = fake(false);
        ray.once(
            Kind::of(&RayMessage::Up { hostname: None }),
            Reply::ok("VPN up").delay(Duration::from_millis(300)),
        );
        let guard = InFlight::new();
        let a = admin(&ray);

        let first = begin_toggle(&guard).expect("first click");
        let running = tokio::spawn({
            let a = a.clone();
            async move { run_toggle(&a, first, true).await }
        });
        // Second click while the first runs.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(guard.busy());
        assert!(begin_toggle(&guard).is_none(), "second click dropped");

        assert_eq!(running.await.unwrap(), ToggleOutcome::Done);
        assert!(!guard.busy(), "slot freed after the answer");
        assert_eq!(ray.request_kinds(), ["Up"]);

        // A later, separate click works again.
        let slot = begin_toggle(&guard).expect("free again");
        assert_eq!(run_toggle(&a, slot, false).await, ToggleOutcome::Done);
        assert_eq!(ray.request_kinds(), ["Up", "Down"]);
        assert!(!ray.is_active(), "fake flipped to standby by Down");
    }

    #[tokio::test]
    async fn app_mode_refusal_becomes_app_mode_outcome() {
        let ray = fake(true);
        ray.set_app_mode(true);
        let slot = begin_toggle(&InFlight::new()).unwrap();
        assert_eq!(
            run_toggle(&admin(&ray), slot, false).await,
            ToggleOutcome::AppMode
        );
        assert_eq!(ray.request_kinds(), ["Down"]);
    }

    #[tokio::test]
    async fn other_errors_are_one_clean_line() {
        let ray = fake(true);
        ray.set_auth(nest_testkit::fake_ray::Auth::NotOperator);
        let slot = begin_toggle(&InFlight::new()).unwrap();
        match run_toggle(&admin(&ray), slot, false).await {
            ToggleOutcome::Failed(msg) => {
                assert!(msg.contains("operator"), "{msg}");
                assert!(!msg.contains('\n'), "{msg}");
            }
            other => panic!("{other:?}"),
        }
        // Nothing reachable: still a failure, not a panic.
        let gone = RayAdmin::new(RayClient::new("/nonexistent/rayfish.sock"))
            .with_socket_owner(SocketOwner::CurrentUser);
        let slot = begin_toggle(&InFlight::new()).unwrap();
        assert!(matches!(
            run_toggle(&gone, slot, true).await,
            ToggleOutcome::Failed(_)
        ));
    }

    #[test]
    fn outcome_mapping() {
        assert_eq!(
            ToggleOutcome::of(Ok("already up".into())),
            ToggleOutcome::Done
        );
        assert_eq!(
            ToggleOutcome::of(Err(NestError::RayManagedByApp)),
            ToggleOutcome::AppMode
        );
        assert_eq!(
            ToggleOutcome::of(Err(NestError::Ray {
                message: "bad\u{202E}\nthing".into()
            })),
            ToggleOutcome::Failed("Rayfish: bad??thing".into())
        );
    }

    /// Writes the real pasteboard, so it is opt-in.
    #[tokio::test]
    #[ignore = "writes the real system clipboard; run by hand on a desktop session"]
    async fn copy_puts_exactly_the_text_on_the_clipboard() {
        copy_text("desktop.home.ray".into()).await.unwrap();
        let got = tokio::task::spawn_blocking(|| arboard::Clipboard::new().unwrap().get_text())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, "desktop.home.ray");
    }
}
