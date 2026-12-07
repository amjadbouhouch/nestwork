//! The menu bar icon and its native menu. S-M0: icon + "Quit Nestwork";
//! S-M5 renders `nest_ui::view::MenuModel` here.

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Runtime};

/// Template image: black + alpha only; macOS tints it for light/dark menu bars.
const TEMPLATE_ICON: &[u8] = include_bytes!("../icons/tray-template.png");

const TRAY_ID: &str = "nestwork";
const QUIT_ID: &str = "quit";

/// Build the tray icon. Called once from the Tauri `setup` hook.
pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let title = MenuItem::with_id(
        app,
        "title",
        format!("Nestwork {}", env!("CARGO_PKG_VERSION")),
        false,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, QUIT_ID, "Quit Nestwork", true, Some("CmdOrCtrl+Q"))?;
    let menu = Menu::with_items(app, &[&title, &PredefinedMenuItem::separator(app)?, &quit])?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(Image::from_bytes(TEMPLATE_ICON)?)
        .icon_as_template(true)
        .tooltip("Nestwork")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| {
            if event.id() == QUIT_ID {
                // Quits the menu only; the engine LaunchAgent keeps running (plan §10 Q8).
                app.exit(0);
            }
        })
        .build(app)?;
    Ok(())
}
