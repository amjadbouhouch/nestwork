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
//!   from the model on screen, so a click does what the row said.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use nest_core::Paths;
use nest_core::ray::mutate::RayAdmin;
use nest_ui::view::{
    Action, EngineState, InFlight, LocalFacts, MenuInput, MenuModel, PENDING_TOGGLE_FOR,
    PendingToggle, Row, RowKind, Setup, menu_text,
};
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Runtime};

use crate::actions::{self, ToggleOutcome};
use crate::live::{self, Snapshot, Sources};
use crate::windows;

/// Template image: black + alpha only; macOS tints it for light/dark menu bars.
const TEMPLATE_ICON: &[u8] = include_bytes!("../icons/tray-template.png");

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
}

/// Tauri-managed state of the tray.
pub struct Shared<R: Runtime> {
    state: Mutex<State>,
    toggle: InFlight,
    login: InFlight,
    restart: InFlight,
    admin: RayAdmin,
    shown: Mutex<Shown<R>>,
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
    };
    let toggle = InFlight::new();
    let login = InFlight::new();
    let model = model_for(&mut state, Busy::default(), Instant::now());
    let (menu, items) = build_menu(app, &model.rows)?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(Image::from_bytes(TEMPLATE_ICON)?)
        .icon_as_template(true)
        .tooltip(&model.tooltip)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| on_click(app, event.id().as_ref()))
        .build(app)?;

    let admin = RayAdmin::from_env();
    let owner = admin.socket_owner();
    app.manage(Shared {
        state: Mutex::new(state),
        toggle,
        login,
        restart: InFlight::new(),
        admin,
        shown: Mutex::new(Shown { model, items }),
    });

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

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Which in-flight slots are taken.
#[derive(Debug, Clone, Copy, Default)]
struct Busy {
    toggle: bool,
    login: bool,
    restart: bool,
}

/// The model for `state` at `now`: first drops a pending Connected change
/// that a reading confirmed or that is too old ([`PendingToggle::settle`]).
fn model_for(state: &mut State, busy: Busy, now: Instant) -> MenuModel {
    let active = state.engine.overview().map(|o| o.active);
    state.pending = PendingToggle::settle(state.pending, active, now);
    MenuModel::build(&MenuInput {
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
    })
}

/// Show the current state: posts a task to the main thread that builds the
/// model from the state as it is when the task runs (module docs).
fn refresh<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(shared) = handle.try_state::<Shared<R>>() else {
            return;
        };
        let model = {
            let mut state = lock(&shared.state);
            model_for(
                &mut state,
                Busy {
                    toggle: shared.toggle.busy(),
                    login: shared.login.busy(),
                    restart: shared.restart.busy(),
                },
                Instant::now(),
            )
        };
        if let Err(e) = show(&handle, model) {
            eprintln!("Nestwork: cannot update the menu: {e}");
        }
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
    shown.model = model;
    Ok(())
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
            let accel = (row.id == "quit").then_some("CmdOrCtrl+Q");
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
            let s = Submenu::with_id(app, row.id.as_str(), text, row.enabled)?;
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
                    eprintln!("Nestwork: {e}");
                }
            });
        }
        Some(Action::Open(kind)) => windows::open(app, kind),
        Some(Action::SetOpenAtLogin(on)) => open_at_login(app, &shared, on),
        // Quits the menu only; the engine LaunchAgent keeps running (plan §10 Q8).
        Some(Action::Quit) => app.exit(0),
        None => {}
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
        }
    }

    fn toggle_row(m: &MenuModel) -> (String, RowKind, bool) {
        let r = m.find("connected").unwrap();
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
            ("Disconnecting…".into(), RowKind::Check(false), false)
        );
        assert_eq!(s.pending, pending, "kept while the reading is old");

        // The reading catches up.
        s.engine = state(false, None).engine;
        let m = model_for(&mut s, Busy::default(), t0 + Duration::from_secs(2));
        assert_eq!(
            toggle_row(&m),
            ("Connected".into(), RowKind::Check(false), true)
        );
        assert_eq!(s.pending, None);

        // Never catches up: after the limit the reading is shown as it is.
        let mut s = state(true, pending);
        let m = model_for(&mut s, Busy::default(), t0 + PENDING_TOGGLE_FOR);
        assert_eq!(
            toggle_row(&m),
            ("Connected".into(), RowKind::Check(true), true)
        );
        assert_eq!(s.pending, None);
    }
}
