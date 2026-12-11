//! Tauri codegen inputs (tauri.conf.json, Info.plist, capabilities/, icons) on
//! macOS and Windows (X-WA1; on Windows also the exe's icon and manifest from
//! `icons/icon.ico`). Linux builds the stub in main.rs and needs nothing here.

/// Every app command. Each gets an `allow-<name>` permission that a window's
/// capability must grant; with the list declared, an ungranted command is
/// refused (Tauri ACL). Keep in sync with `commands::handler`.
#[cfg(any(target_os = "macos", target_os = "windows"))]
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
    "main_page",
    "main_connect",
    "main_send_files",
    "main_clear_drop",
    "main_accept_file",
    "main_reject_file",
    "main_show_folder",
    "main_cancel_transfer",
    "main_files_approval",
    "main_show_file",
    "main_rename_preview",
    "main_rename",
    "main_make_coordinator",
    "main_cancel_coordinator",
];

fn main() {
    // `cfg(tray_app)`: the targets that build the tray app (Tauri) rather
    // than the stub, for main.rs and the tests (one name instead of
    // `any(target_os = "macos", target_os = "windows")` everywhere).
    println!("cargo::rustc-check-cfg=cfg(tray_app)");
    // Branch on the target, not the host (`cfg!` in a build script is the host).
    let target = std::env::var("CARGO_CFG_TARGET_OS");
    if matches!(target.as_deref(), Ok("macos" | "windows")) {
        println!("cargo::rustc-cfg=tray_app");
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let attrs = tauri_build::Attributes::new()
                .app_manifest(tauri_build::AppManifest::new().commands(APP_COMMANDS));
            if let Err(e) = tauri_build::try_build(attrs) {
                println!("cargo::error=tauri-build: {e:#}");
            }
        }
    }
}
