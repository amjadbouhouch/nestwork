//! Webview → Rust boundary (High review): typed Tauri commands only, string
//! lengths capped, no generic "run" or path arguments.
//!
//! Adding a command: write it in its slice's file, add it to
//! [`handler`], to `APP_COMMANDS` in `build.rs` (so it gets an `allow-<name>`
//! permission), and to the one window's capability in `capabilities/` that
//! needs it. A command not granted there is refused for every window.

pub mod approvals;
pub mod invite;
pub mod main_window;
pub mod setup;

/// The invoke handler with every app command.
pub fn handler<R: tauri::Runtime>() -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static
{
    tauri::generate_handler![
        setup::setup_view,
        setup::setup_check,
        setup::setup_rayfish,
        setup::setup_create,
        setup::setup_join,
        setup::setup_engine,
        setup::setup_open_rayfish,
        setup::setup_close,
        invite::invite_networks,
        invite::invite_list,
        invite::invite_create,
        invite::invite_qr,
        invite::invite_copy,
        invite::invite_revoke,
        approvals::approvals_load,
        approvals::approvals_decide_request,
        approvals::approvals_decide_engine,
        main_window::main_subscribe,
        main_window::main_ping,
        main_window::main_copy,
        main_window::main_page,
        main_window::main_connect,
        main_window::main_send_files,
        main_window::main_clear_drop,
        main_window::main_accept_file,
        main_window::main_reject_file,
        main_window::main_show_folder,
        main_window::main_cancel_transfer,
        main_window::main_files_approval,
        main_window::main_show_file,
        main_window::main_rename_preview,
        main_window::main_rename,
        main_window::main_make_coordinator,
        main_window::main_cancel_coordinator,
    ]
}
