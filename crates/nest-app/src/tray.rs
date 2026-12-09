//! The menu bar icon and its native menu (S-M5): renders
//! `nest_ui::view::MenuModel` and runs its actions.
//!
//! - State: the latest live reading ([`crate::live`]), the toggle's
//!   in-flight slot and its last outcome live in [`Shared`] (Tauri state).
//!   Any change calls [`refresh`], which posts a task to the main thread;
//!   the task builds the model from the state *at that moment* and shows it.
//!   Tasks run in posting order and each reads the newest state, so the last
//!   one always shows the newest state (a model built earlier on another
//!   thread can never land last). Locks: the task takes `state`, builds,
//!   releases it, then takes `shown`; the two are never held together, and
//!   neither is held across a call that can re-enter (`refresh` from the main
//!   thread runs its task at once).
//! - Rendering happens on the main thread only (Tauri/muda menus are
//!   main-thread objects; tauri-2.12.7 `menu/mod.rs:26-40` hops there for
//!   every call, and a call made on the main thread runs at once,
//!   tauri-runtime-wry-2.12.5 `lib.rs:259-270`). When the new model has the
//!   same rows as the shown one ([`MenuModel::same_shape`]) the items are
//!   updated in place (`set_text` / `set_enabled` / `set_checked`), so an
//!   open menu stays open; otherwise the menu is rebuilt with `set_menu`
//!   (plan R6).
//! - Clicks arrive on the main thread with the item id; the action comes
//!   from the model on screen, so a click does what the row said. The
//!   switch row's view ([`crate::menu_switch`]) sends its clicks through the
//!   same path, as a click on the Connected row it is drawn over.
//! - Device rows carry a dot image (green / grey / ring, made from
//!   `nest_ui::view::dot_rgba`). When the menu opens (menu tracking begins,
//!   seen by [`crate::menu_switch`]; the tray icon's click as a fallback),
//!   the idle devices it lists are pinged in the background, each at most
//!   once a minute and at most four at a time (`nest_ui::view::IdleChecks`
//!   decides which and when); the rows show "Checking…" and then the
//!   answer. Opening the main window does the same.
//! - The main window ([`crate::commands::main_window`]) shows the same
//!   input: every [`refresh`] also hands it the [`MenuInput`] it built.
//! - Files (F-1): a background task reads Rayfish's file lists
//!   (`ListFiles`, an open read) every [`FILES_EVERY`], every
//!   [`FILES_EVERY_OPEN`] while the main window is open, and at once after
//!   the window sent, accepted or rejected a file ([`files_changed`]). The
//!   menu shows "N files waiting…" from it; the window its Files page.
//! - Windows (X-WA1): the same model ([`Platform::Windows`]: "This PC", no
//!   setup window rows yet, no main window yet). There is no native switch:
//!   the switch row is its check row `Nestwork — <state>`. The icon is the
//!   colored app icon (no template images in the notification area); a left
//!   click opens the menu, and that click starts the idle checks. Without a
//!   WebView2 runtime the tray works as usual and the rows that open a
//!   window are disabled.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nest_core::Paths;
use nest_core::ray::RayClient;
use nest_core::ray::model::{Machine, clean_message};
use nest_core::ray::mutate::RayAdmin;
#[cfg(target_os = "macos")]
use nest_ui::view::SWITCH_ROW_ID;
use nest_ui::view::{
    Action, DOT_IMAGE_PX, Dot, EngineState, FilesReading, IDLE_CHECK_PROBES, IDLE_CHECK_TIMEOUT,
    IDLE_CHECK_VALID_FOR, IdleChecks, InFlight, LocalFacts, MenuInput, MenuModel,
    PENDING_TOGGLE_FOR, PendingToggle, Platform, Row, RowKind, Setup, dot_rgba, idle_check_replied,
    menu_text,
};
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Runtime};

use crate::actions::{self, ToggleOutcome};
use crate::commands::invite::Invite;
use crate::commands::main_window::{self, MainWindow};
use crate::live::{self, Snapshot, Sources};
#[cfg(target_os = "macos")]
use crate::menu_switch;
use crate::windows;

/// Template image: black + alpha only; macOS tints it for light/dark menu bars.
#[cfg(target_os = "macos")]
const TRAY_ICON: &[u8] = include_bytes!("../icons/tray-template.png");
/// Windows: the app icon at 32 px (white mesh on teal; reads on light and
/// dark taskbars).
#[cfg(windows)]
const TRAY_ICON: &[u8] = include_bytes!("../icons/tray-windows.png");

const TRAY_ID: &str = "nestwork";

/// What the menu is built from, besides the toggle's slot.
#[derive(Debug)]
struct State {
    engine: EngineState,
    local: LocalFacts,
    /// Rayfish refused `Up`/`Down` as managed by Rayfish.app. Stays set
    /// until the app restarts; fed to the setup detection as a refusal.
    app_refused: bool,
    toggle_error: Option<String>,
    /// Rayfish accepted this Connected change; no reading shows it yet.
    pending: Option<PendingToggle>,
    open_at_login: Option<bool>,
    login_error: Option<String>,
    /// The last "Restart engine" failed; cleared once the engine answers.
    engine_error: Option<String>,
    /// The menu's pings of idle devices (started when the menu opens).
    checks: IdleChecks,
    /// No WebView2 runtime (Windows; checked once at start).
    webview_missing: bool,
    /// The last read of Rayfish's file lists (F-1).
    files: FilesReading,
}

/// How often the file lists are read while the main window is closed.
pub const FILES_EVERY: Duration = Duration::from_secs(5);

/// How often while it is open (transfer progress).
pub const FILES_EVERY_OPEN: Duration = Duration::from_secs(1);

/// Tauri-managed state of the tray.
pub struct Shared<R: Runtime> {
    state: Mutex<State>,
    toggle: InFlight,
    login: InFlight,
    restart: InFlight,
    admin: RayAdmin,
    shown: Mutex<Shown<R>>,
    /// Wakes the file-list task for a read at once.
    files_wake: Arc<tokio::sync::Notify>,
}

impl<R: Runtime> Shared<R> {
    /// The app's Rayfish admin (socket checks as for every change).
    pub(crate) fn admin(&self) -> &RayAdmin {
        &self.admin
    }
}

/// The menu on screen: its model and the native item of every row id.
struct Shown<R: Runtime> {
    model: MenuModel,
    items: HashMap<String, Item<R>>,
}

enum Item<R: Runtime> {
    Normal(MenuItem<R>),
    Check(CheckMenuItem<R>),
    Sub(Submenu<R>),
}

/// Build the tray icon and start the live loop. Called once from the Tauri
/// `setup` hook (main thread).
pub fn create<R: Runtime>(app: &AppHandle<R>, paths: &Paths) -> tauri::Result<()> {
    let mut state = State {
        engine: EngineState::Unknown,
        local: LocalFacts::default(),
        app_refused: false,
        toggle_error: None,
        pending: None,
        open_at_login: None,
        login_error: None,
        engine_error: None,
        checks: IdleChecks::new(),
        webview_missing: webview_missing(),
        files: FilesReading::NotRead,
    };
    let toggle = InFlight::new();
    let login = InFlight::new();
    let model = MenuModel::build(&input_for(&mut state, Busy::default(), Instant::now()));
    let (menu, items) = build_menu(app, &model.rows)?;

    let builder = TrayIconBuilder::with_id(TRAY_ID).icon(Image::from_bytes(TRAY_ICON)?);
    #[cfg(target_os = "macos")]
    let builder = builder.icon_as_template(true);
    #[cfg_attr(
        windows,
        allow(unused_variables, reason = "the switch row is macOS only")
    )]
    let tray = builder
        .tooltip(&model.tooltip)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| on_click(app, event.id().as_ref()))
        // Windows: a click opens the menu; this starts the idle checks.
        // macOS: fallback for the start of menu tracking (menu_switch.rs, the
        // early path). tray-icon emits the button-down click before `performClick`
        // (tray-icon-0.25.1 src/platform_impl/macos/mod.rs:320-330, 350-360),
        // but Tauri forwards tray events through its event loop proxy
        // (tauri-2.12.7 src/app.rs:2528-2530), so this runs after the menu
        // has opened. A second call pings nothing new (`IdleChecks::due`).
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button_state: MouseButtonState::Down,
                ..
            } = event
            {
                menu_opened(tray.app_handle());
            }
        })
        .build(app)?;

    // The native switch row (menu_switch.rs). The closure runs on the main
    // thread (we are on it: the setup hook).
    #[cfg(target_os = "macos")]
    install_switch(app, &tray, &model)?;

    let admin = RayAdmin::from_env();
    let owner = admin.socket_owner();
    app.manage(MainWindow::new());
    app.manage(Invite::new(admin.clone()));
    let files_wake = Arc::new(tokio::sync::Notify::new());
    app.manage(Shared {
        state: Mutex::new(state),
        toggle,
        login,
        restart: InFlight::new(),
        admin,
        shown: Mutex::new(Shown { model, items }),
        files_wake: files_wake.clone(),
    });
    tauri::async_runtime::spawn(files_loop(app.clone(), files_wake));

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let on = actions::read_open_at_login().await;
        if let Some(shared) = handle.try_state::<Shared<R>>() {
            lock(&shared.state).open_at_login = on;
        }
        refresh(&handle);
    });

    let handle = app.clone();
    tauri::async_runtime::spawn(live::run(
        Sources::new(paths, owner),
        live::TIMING,
        move |snap: Snapshot| {
            if let Some(shared) = handle.try_state::<Shared<R>>() {
                let mut s = lock(&shared.state);
                if let EngineState::Reachable(_) = snap.engine {
                    s.engine_error = None;
                }
                s.engine = snap.engine;
                s.local = snap.local;
            }
            refresh(&handle);
        },
    ));
    Ok(())
}

/// The native switch row over the Connected row (macOS).
#[cfg(target_os = "macos")]
fn install_switch<R: Runtime>(
    app: &AppHandle<R>,
    tray: &tauri::tray::TrayIcon<R>,
    model: &MenuModel,
) -> tauri::Result<()> {
    let handle = app.clone();
    let switch = model.switch.clone();
    tray.with_inner_tray_icon(move |inner| {
        let Some(mtm) = objc2_foundation::MainThreadMarker::new() else {
            return;
        };
        if let Some(item) = inner.ns_status_item() {
            let opened = handle.clone();
            menu_switch::install(
                mtm,
                &item,
                switch,
                move || on_click(&handle, SWITCH_ROW_ID),
                move || menu_opened(&opened),
            );
        }
    })
}

/// A window can open: false without a WebView2 runtime (Windows), when the
/// menu greys its window rows too.
pub fn windows_available<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<Shared<R>>()
        .is_none_or(|shared| !lock(&shared.state).webview_missing)
}

/// No WebView2 runtime is installed: `GetAvailableCoreWebView2BrowserVersionString`
/// found none (wry `webview_version`).
#[cfg(windows)]
fn webview_missing() -> bool {
    tauri::webview_version().is_err()
}

/// macOS always has WebKit.
#[cfg(target_os = "macos")]
fn webview_missing() -> bool {
    false
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Which in-flight slots are taken.
#[derive(Debug, Clone, Copy, Default)]
struct Busy {
    toggle: bool,
    login: bool,
    restart: bool,
}

/// The model for `state` at `now` ([`input_for`]).
#[cfg(test)]
fn model_for(state: &mut State, busy: Busy, now: Instant) -> MenuModel {
    MenuModel::build(&input_for(state, busy, now))
}

/// The menu's input for `state` at `now`: first drops a pending Connected
/// change that a reading confirmed or that is too old
/// ([`PendingToggle::settle`]).
fn input_for(state: &mut State, busy: Busy, now: Instant) -> MenuInput {
    let active = state.engine.overview().map(|o| o.active);
    state.pending = PendingToggle::settle(state.pending, active, now);
    MenuInput {
        platform: Platform::current(),
        webview_missing: state.webview_missing,
        setup: Setup::detect(state.engine.overview(), &state.local, state.app_refused),
        engine: state.engine.clone(),
        toggle_busy: busy.toggle,
        toggle_error: state.toggle_error.clone(),
        pending_connected: state.pending.map(|p| p.wanted),
        open_at_login: state.open_at_login,
        login_busy: busy.login,
        login_error: state.login_error.clone(),
        engine_busy: busy.restart,
        engine_error: state.engine_error.clone(),
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        idle_checks: state.checks.view(now),
        files: state.files.clone(),
    }
}

/// Read Rayfish's file lists in a loop (module docs). Each read has the
/// client's own time limit; the senders are named from the latest reading.
async fn files_loop<R: Runtime>(app: AppHandle<R>, wake: Arc<tokio::sync::Notify>) {
    let client = RayClient::from_env();
    loop {
        // Read only while there is a Rayfish status reading (no polling
        // while Rayfish is missing, stopped or not set up).
        let (overview, skipped) = app
            .try_state::<Shared<R>>()
            .map(|s| {
                let s = lock(&s.state);
                (s.engine.overview().cloned(), s.engine.files_not_read())
            })
            .unwrap_or((None, Some(FilesReading::NotRead)));
        let reading = match skipped {
            Some(not_read) => not_read,
            None => {
                let limit = client.timeout() + Duration::from_secs(1);
                match tokio::time::timeout(limit, client.list_files(overview.as_ref())).await {
                    Ok(Ok(q)) => FilesReading::Read(q),
                    Ok(Err(e)) => FilesReading::Failed(clean_message(&e.to_string())),
                    Err(_) => FilesReading::Failed("Rayfish did not answer in time".into()),
                }
            }
        };
        let changed = match app.try_state::<Shared<R>>() {
            Some(shared) => {
                let mut s = lock(&shared.state);
                let changed = s.files != reading;
                s.files = reading;
                changed
            }
            None => false,
        };
        if changed {
            refresh(&app);
        }
        let every = if app.get_webview_window(main_window::LABEL).is_some() {
            FILES_EVERY_OPEN
        } else {
            FILES_EVERY
        };
        tokio::select! {
            () = tokio::time::sleep(every) => {}
            () = wake.notified() => {}
        }
    }
}

/// Read the file lists again now (after a send, accept or reject).
pub(crate) fn files_changed<R: Runtime>(app: &AppHandle<R>) {
    if let Some(shared) = app.try_state::<Shared<R>>() {
        shared.files_wake.notify_one();
    }
}

/// The menu (or the main window) is opening. Pings what
/// [`IdleChecks::due`] returns in the background (never blocking the menu);
/// the devices it put in line show "Checking…" until their answer comes.
pub(crate) fn menu_opened<R: Runtime>(app: &AppHandle<R>) {
    let Some(shared) = app.try_state::<Shared<R>>() else {
        return;
    };
    let start = {
        let mut s = lock(&shared.state);
        let State { engine, checks, .. } = &mut *s;
        let Some(o) = engine.overview() else {
            return;
        };
        checks.due(o, Instant::now())
    };
    refresh(app);
    start_checks(app, start);
}

/// Pings each of `machines` in the background; each ended ping reports to
/// [`IdleChecks::record`] and pings what that returns (the next in line).
fn start_checks<R: Runtime>(app: &AppHandle<R>, machines: Vec<Machine>) {
    for machine in machines {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let replied = ping_once(&machine).await;
            let next = match handle.try_state::<Shared<R>>() {
                Some(shared) => {
                    let mut s = lock(&shared.state);
                    let State { engine, checks, .. } = &mut *s;
                    checks.record(
                        &machine.endpoint_id,
                        replied,
                        engine.overview(),
                        Instant::now(),
                    )
                }
                None => return,
            };
            refresh(&handle);
            start_checks(&handle, next);
            // Redraw when the answer stops counting ("Not checked").
            tokio::time::sleep(IDLE_CHECK_VALID_FOR).await;
            refresh(&handle);
        });
    }
}

/// One Rayfish `Ping` request to `machine` (its full endpoint id), within
/// [`IDLE_CHECK_TIMEOUT`] for the whole exchange, dial included; what
/// counts as an answer is [`idle_check_replied`]'s call.
async fn ping_once(machine: &Machine) -> bool {
    let client = RayClient::from_env().with_timeout(IDLE_CHECK_TIMEOUT);
    let ping = client.ping_machine(machine, IDLE_CHECK_PROBES, Duration::ZERO);
    let report = tokio::time::timeout(IDLE_CHECK_TIMEOUT, ping)
        .await
        .ok()
        .and_then(Result::ok);
    idle_check_replied(report.as_ref())
}

/// Show the current state: posts a task to the main thread that builds the
/// model from the state as it is when the task runs (module docs), and
/// hands the same input to the main window.
pub(crate) fn refresh<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(shared) = handle.try_state::<Shared<R>>() else {
            return;
        };
        let input = {
            let mut state = lock(&shared.state);
            input_for(
                &mut state,
                Busy {
                    toggle: shared.toggle.busy(),
                    login: shared.login.busy(),
                    restart: shared.restart.busy(),
                },
                Instant::now(),
            )
        };
        if let Err(e) = show(&handle, MenuModel::build(&input)) {
            crate::logs::error(format_args!("cannot update the menu: {e}"));
        }
        main_window::publish(&handle, &input);
    });
}

/// Main thread: put `model` on screen, in place when the rows match.
fn show<R: Runtime>(app: &AppHandle<R>, model: MenuModel) -> tauri::Result<()> {
    let Some(shared) = app.try_state::<Shared<R>>() else {
        return Ok(());
    };
    let mut shown = lock(&shared.shown);
    if shown.model == model {
        return Ok(());
    }
    let tray = app.tray_by_id(TRAY_ID);
    if shown.model.same_shape(&model) {
        update_in_place(&shown.items, &shown.model.rows, &model.rows)?;
    } else {
        let (menu, items) = build_menu(app, &model.rows)?;
        if let Some(t) = &tray {
            t.set_menu(Some(menu))?;
        }
        shown.items = items;
    }
    if shown.model.tooltip != model.tooltip
        && let Some(t) = &tray
    {
        t.set_tooltip(Some(&model.tooltip))?;
    }
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2_foundation::MainThreadMarker::new() {
        menu_switch::show(mtm, &model.switch);
    }
    shown.model = model;
    Ok(())
}

/// The image of a device row's dot (`nest_ui::view::dot_rgba`).
fn dot_image(dot: Dot) -> Image<'static> {
    Image::new_owned(dot_rgba(dot), DOT_IMAGE_PX, DOT_IMAGE_PX)
}

fn update_in_place<R: Runtime>(
    items: &HashMap<String, Item<R>>,
    old: &[Row],
    new: &[Row],
) -> tauri::Result<()> {
    for (o, n) in old.iter().zip(new) {
        match items.get(&n.id) {
            Some(Item::Normal(i)) => {
                if o.label != n.label {
                    i.set_text(menu_text(&n.label))?;
                }
                if o.enabled != n.enabled {
                    i.set_enabled(n.enabled)?;
                }
            }
            Some(Item::Check(i)) => {
                if o.label != n.label {
                    i.set_text(menu_text(&n.label))?;
                }
                if o.enabled != n.enabled {
                    i.set_enabled(n.enabled)?;
                }
                // Compare with the item, not the old model: muda flips a
                // check item itself on click (muda-0.20.0
                // src/platform_impl/macos/mod.rs:827-836).
                let want = n.kind == RowKind::Check(true);
                if i.is_checked()? != want {
                    i.set_checked(want)?;
                }
            }
            Some(Item::Sub(i)) => {
                if o.label != n.label {
                    i.set_text(menu_text(&n.label))?;
                }
                if o.enabled != n.enabled {
                    i.set_enabled(n.enabled)?;
                }
                if o.icon != n.icon {
                    i.set_icon(n.icon.map(dot_image))?;
                }
                update_in_place(items, &o.children, &n.children)?;
            }
            None => {} // separators
        }
    }
    Ok(())
}

type Built<R> = (Menu<R>, HashMap<String, Item<R>>);

fn build_menu<R: Runtime>(app: &AppHandle<R>, rows: &[Row]) -> tauri::Result<Built<R>> {
    let menu = Menu::new(app)?;
    let mut items = HashMap::new();
    for row in rows {
        let item = build_item(app, row, &mut items)?;
        menu.append(item.as_ref())?;
    }
    Ok((menu, items))
}

fn build_item<R: Runtime>(
    app: &AppHandle<R>,
    row: &Row,
    items: &mut HashMap<String, Item<R>>,
) -> tauri::Result<Box<dyn IsMenuItem<R>>> {
    let text = menu_text(&row.label);
    Ok(match row.kind {
        RowKind::Separator => Box::new(PredefinedMenuItem::separator(app)?),
        RowKind::Item => {
            // macOS shows ⌘Q in the menu; a Windows tray menu has no
            // shortcuts.
            let accel = (cfg!(target_os = "macos") && row.id == "quit").then_some("CmdOrCtrl+Q");
            let i = MenuItem::with_id(app, row.id.as_str(), text, row.enabled, accel)?;
            items.insert(row.id.clone(), Item::Normal(i.clone()));
            Box::new(i)
        }
        RowKind::Check(checked) => {
            let i = CheckMenuItem::with_id(
                app,
                row.id.as_str(),
                text,
                row.enabled,
                checked,
                None::<&str>,
            )?;
            items.insert(row.id.clone(), Item::Check(i.clone()));
            Box::new(i)
        }
        RowKind::Submenu => {
            // A dot is the item's image (tauri-2.12.7 src/menu/submenu.rs:171-197,
            // set_icon :411-417; muda draws it 18 pt high).
            let s = match row.icon {
                Some(dot) => Submenu::with_id_and_icon(
                    app,
                    row.id.as_str(),
                    text,
                    row.enabled,
                    Some(dot_image(dot)),
                )?,
                None => Submenu::with_id(app, row.id.as_str(), text, row.enabled)?,
            };
            for child in &row.children {
                let c = build_item(app, child, items)?;
                s.append(c.as_ref())?;
            }
            items.insert(row.id.clone(), Item::Sub(s.clone()));
            Box::new(s)
        }
    })
}

/// Main thread: a click on item `id`.
fn on_click<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let Some(shared) = app.try_state::<Shared<R>>() else {
        return;
    };
    let action = {
        let shown = lock(&shared.shown);
        // Undo muda's own check flip: the item shows Rayfish's state, which
        // changes only when Rayfish says so.
        if let (Some(Item::Check(i)), Some(row)) = (shown.items.get(id), shown.model.find(id)) {
            let _ = i.set_checked(row.kind == RowKind::Check(true));
        }
        shown.model.action(id).cloned()
    };
    match action {
        Some(Action::SetConnected(up)) => toggle(app, &shared, up),
        Some(Action::Copy(text)) => {
            tauri::async_runtime::spawn(async move {
                if let Err(e) = actions::copy_text(text).await {
                    crate::logs::error(e);
                }
            });
        }
        Some(Action::Open(kind)) => windows::open(app, kind),
        Some(Action::SetOpenAtLogin(on)) => open_at_login(app, &shared, on),
        // Quits the menu only; the engine keeps running (plan §10 Q8): the
        // LaunchAgent on macOS, its own process on Windows (engine_host.rs).
        Some(Action::Quit) => app.exit(0),
        None => {}
    }
}

/// The main window's switch (M-R4): the menu's own toggle, with the same
/// one-at-a-time slot, so the two always agree and a click on either while
/// one runs does nothing. Main thread.
pub fn set_connected<R: Runtime>(app: &AppHandle<R>, up: bool) {
    if let Some(shared) = app.try_state::<Shared<R>>() {
        toggle(app, &shared, up);
    }
}

fn toggle<R: Runtime>(app: &AppHandle<R>, shared: &Shared<R>, up: bool) {
    // Taken here, on the click: a second click of a double click finds the
    // slot busy and does nothing.
    let Some(slot) = actions::begin_toggle(&shared.toggle) else {
        return;
    };
    {
        let mut s = lock(&shared.state);
        s.toggle_error = None;
        s.pending = None;
    }
    refresh(app);
    let admin = shared.admin.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let outcome = actions::run_toggle(&admin, slot, up).await;
        let done = outcome == ToggleOutcome::Done;
        if let Some(shared) = handle.try_state::<Shared<R>>() {
            let mut s = lock(&shared.state);
            match outcome {
                ToggleOutcome::Done => {
                    s.pending = Some(PendingToggle {
                        wanted: up,
                        since: Instant::now(),
                    });
                }
                ToggleOutcome::AppMode => s.app_refused = true,
                ToggleOutcome::Failed(msg) => s.toggle_error = Some(msg),
            }
        }
        refresh(&handle);
        if done {
            // No reading may come for a while (Watch waits up to 25 s):
            // look again once the pending state has expired.
            tokio::time::sleep(PENDING_TOGGLE_FOR).await;
            refresh(&handle);
        }
    });
}

/// "Restart engine" (S-M6): one at a time; the row says "Restarting
/// engine…" meanwhile and shows a failure under it. Success shows once the
/// engine answers (the live loop).
pub fn restart_engine<R: Runtime>(app: &AppHandle<R>) {
    let Some(shared) = app.try_state::<Shared<R>>() else {
        return;
    };
    let Some(slot) = shared.restart.try_start() else {
        return;
    };
    lock(&shared.state).engine_error = None;
    refresh(app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = tokio::task::spawn_blocking(crate::commands::setup::restart_engine)
            .await
            .unwrap_or_else(|_| Err("the restart did not finish".to_owned()));
        drop(slot);
        if let Some(shared) = handle.try_state::<Shared<R>>() {
            lock(&shared.state).engine_error = result.err();
        }
        refresh(&handle);
    });
}

fn open_at_login<R: Runtime>(app: &AppHandle<R>, shared: &Shared<R>, on: bool) {
    let Some(slot) = shared.login.try_start() else {
        return;
    };
    lock(&shared.state).login_error = None;
    refresh(app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = actions::set_open_at_login(on).await;
        // Read back what is on disk, whatever happened.
        let now = actions::read_open_at_login().await;
        drop(slot);
        if let Some(shared) = handle.try_state::<Shared<R>>() {
            let mut s = lock(&shared.state);
            s.open_at_login = now;
            s.login_error = result.err();
        }
        refresh(&handle);
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nest_core::engine::EngineView;
    use nest_core::ray::model::Overview;
    use nest_ui::view::SWITCH_ROW_ID;

    use super::*;

    fn overview(active: bool) -> Overview {
        Overview {
            endpoint_id: "aa".repeat(32),
            short_id: "aaaaaaaaaa".into(),
            active,
            daemon_version: "0.5.21".into(),
            networks: Vec::new(),
            pending_networks: Vec::new(),
            inactive_networks: Vec::new(),
            machines: Vec::new(),
        }
    }

    fn state(active: bool, pending: Option<PendingToggle>) -> State {
        State {
            engine: EngineState::Reachable(EngineView {
                version: 1,
                overview: Some(overview(active)),
                ..EngineView::default()
            }),
            local: LocalFacts {
                service: Some(nest_ui::setup::ServiceFacts {
                    program: Some("/usr/local/bin/ray".into()),
                    safe: true,
                }),
                socket: nest_ui::setup::SocketFact::Root,
                ..LocalFacts::default()
            },
            app_refused: false,
            toggle_error: None,
            pending,
            open_at_login: None,
            login_error: None,
            engine_error: None,
            checks: IdleChecks::new(),
            webview_missing: false,
            files: FilesReading::NotRead,
        }
    }

    fn toggle_row(m: &MenuModel) -> (String, RowKind, bool) {
        let r = m.find(SWITCH_ROW_ID).unwrap();
        (r.label.clone(), r.kind, r.enabled)
    }

    /// What `refresh` builds from the state: the wanted state while the
    /// reading lags, the reading once it matches (pending dropped from the
    /// state too), and the reading again after the time limit.
    #[test]
    fn model_for_follows_pending_toggle_then_reading() {
        let t0 = Instant::now();
        let pending = Some(PendingToggle {
            wanted: false,
            since: t0,
        });

        let mut s = state(true, pending);
        let m = model_for(&mut s, Busy::default(), t0 + Duration::from_secs(1));
        assert_eq!(
            toggle_row(&m),
            (
                "Nestwork — Disconnecting…".into(),
                RowKind::Check(false),
                false
            )
        );
        assert_eq!(s.pending, pending, "kept while the reading is old");

        // The reading catches up.
        s.engine = state(false, None).engine;
        let m = model_for(&mut s, Busy::default(), t0 + Duration::from_secs(2));
        assert_eq!(
            toggle_row(&m),
            (
                "Nestwork — Disconnected".into(),
                RowKind::Check(false),
                true
            )
        );
        assert_eq!(s.pending, None);

        // Never catches up: after the limit the reading is shown as it is.
        let mut s = state(true, pending);
        let m = model_for(&mut s, Busy::default(), t0 + PENDING_TOGGLE_FOR);
        assert_eq!(
            toggle_row(&m),
            ("Nestwork — Connected".into(), RowKind::Check(true), true)
        );
        assert_eq!(s.pending, None);
    }
}
