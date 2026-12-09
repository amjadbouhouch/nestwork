//! Tauri codegen inputs (tauri.conf.json, Info.plist, capabilities/, icons) on
//! macOS only. Other targets build the stub in main.rs and need nothing here.

/// Every app command. Each gets an `allow-<name>` permission that a window's
/// capability must grant; with the list declared, an ungranted command is
/// refused (Tauri ACL). Keep in sync with `commands::handler`.
#[cfg(target_os = "macos")]
const APP_COMMANDS: &[&str] = &[
    "setup_view",
    "setup_check",
    "setup_rayfish",
    "setup_create",
    "setup_join",
    "setup_engine",
    "setup_open_rayfish",
    "setup_close",
    "invite_networks",
    "invite_list",
    "invite_create",
    "invite_qr",
    "invite_copy",
    "invite_revoke",
    "approvals_load",
    "approvals_decide_request",
    "approvals_decide_engine",
    "main_subscribe",
    "main_ping",
    "main_copy",
    "main_add_device",
];

fn main() {
    // Branch on the target, not the host (`cfg!` in a build script is the host).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        #[cfg(target_os = "macos")]
        {
            let attrs = tauri_build::Attributes::new()
                .app_manifest(tauri_build::AppManifest::new().commands(APP_COMMANDS));
            if let Err(e) = tauri_build::try_build(attrs) {
                println!("cargo::error=tauri-build: {e:#}");
            }
        }
    }
}
