//! Main window ("Open Nestwork…", M-R2): the window itself and its
//! `main_*` commands. All logic (what the list shows, every text, argument
//! checks, one ping per device) is `nest_ui::view::main_window`; this file
//! is the Tauri glue.
//!
//! Live data: the window reads nothing on its own and has no timer. The
//! tray's `refresh` ([`crate::tray`]), which runs on every live reading,
//! idle check, toggle and ping result, calls [`publish`] with the menu's own
//! input; a changed view goes to the page through the `Channel` the page
//! handed over in `main_subscribe`. Channel messages need no capability
//! (only the channel's own data fetch is exempt from the ACL,
//! tauri-2.12.7 src/webview/mod.rs:2075-2082); the page can call only the
//! commands `capabilities/main.json` grants to this window alone (its
//! `main_*` commands, and the invite and setup-flow commands of the Add a
//! device page), and each command checks the calling window's label as
//! well.
//!
//! Add a device (M-R4): the page holds the invite flow
//! (`commands/invite.rs`) or, on no network, the setup flow's join step
//! (`commands/setup.rs`). The page reports which page it shows
//! (`main_page`; `nest_ui::view::main_window::AddPage`): the join flow
//! lives while the Add page is shown, the invite code while it is shown
//! with the invite part (`publish` drops it when the view stops asking for
//! that part). Leaving the page, a reload (`main_subscribe`) or closing the
//! window drops both.
//!
//! Connected switch (M-R4): `main_connect` takes on/off only and runs the
//! menu's own toggle (`tray::set_connected`) when the window's last view
//! lets the switch be clicked; the result comes with the view.
//!
//! The page sends ids, never text that is copied or sent to Rayfish: a
//! device key (a full endpoint id, checked in nest-ui), a copy kind and an
//! index. The copied text comes from the view Rust built; the machine to
//! ping from the reading.
//!
//! Files (F-1): files dropped on the window come from Tauri's native
//! drag-and-drop event (`WindowEvent::DragDrop`), here in Rust; their
//! paths stay in `nest_ui::view::main_window::files::FileActions` and never
//! reach the page, which sees cleaned names and sends back a drop number
//! and a device key. Accept and reject take an offer id the last reading
//! lists as waiting (and `RayAdmin` checks a fresh listing again). "Show
//! folder" opens the folder Nestwork asks Rayfish to save into (the user's
//! `Downloads`), never a path from Rayfish or a peer, and never a received
//! file.
//!
//! F-2: a drop is staged, then the page hears where it landed
//! (`MainPush::Dropped`, in CSS pixels) and sends it to the device under
//! the point or the device shown, or keeps it with a "Send to" choice.
//! Cancel takes a transfer id the last reading lists as a send from here
//! that is offered or moving (`RayAdmin::cancel_transfer` checks again),
//! or (F-3) a receive it lists as moving: the engine stops it and rejects
//! its offer (`nest_core::ray::receive::cancel_file`; without an engine,
//! the app does). Cancel on a queued offer (F-3) is `main_reject_file`
//! (`files::decision_for` makes it a Cancel): the engine marks the offer
//! never to be saved on its own, then rejects it
//! (`nest_core::ray::receive::cancel_queued`).
//! "Show in folder" takes a received file's number from the engine's view;
//! the file is checked (`files::reveal_target`: a regular file directly in
//! Downloads) and selected in Finder / File Explorer, never opened or run.
//! The "Require approval" switch sends on/off only.
//!
//! Rename (R-1): this computer only. The page sends the text typed in the
//! field and nothing else (no device key: only this computer can be
//! renamed); `nest_ui::view::main_window::rename` folds it, shows the line
//! under the field, and renames this computer on every network it is on
//! through the tray's `RayAdmin` (operator rights, one `SetHostname` per
//! network), one rename at a time.
//!
//! Coordinators (C-1): a device's page offers Make coordinator on each
//! network this computer coordinates and the device is on without the key.
//! The page asks first (a dialog), then sends the device key and the
//! network's name as the view shows it; `nest_ui::view::main_window::coordinator`
//! takes them only when they name a device and network of the last reading
//! that still qualify, and the tray's `RayAdmin` sends the reading's own
//! network name and endpoint id (operator rights; it checks again). Cancel
//! drops a grant that waits for its device. One change at a time; which
//! grants wait is read from Rayfish when the page subscribes, when the
//! window comes to the front, and after each change.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nest_core::Paths;
use nest_core::ray::RayClient;
use nest_core::ray::model::Overview;
use nest_core::ray::receive::{ReceiveView, cancel_file, cancel_queued, set_require_approval};
use nest_core::ray::transfer::{Accepted, downloads_dir};
use nest_ui::view::main_window::coordinator::{self, Grants, Op};
use nest_ui::view::main_window::files::{
    Decision, FileActions, cancel_target, decision_for, drop_point, reveal_target, transfer_floor,
    waiting_target,
};
use nest_ui::view::main_window::rename::{self, RenamePreview, RenameView, Renames};
use nest_ui::view::main_window::{
    AddChange, AddPage, CopyKind, MainPush, MainView, PING_INTERVAL, PING_PROBES, Page,
    PingRefused, Pings, WINDOW_LABEL, WINDOW_TITLE, ping_error, ping_limit, ping_target,
    ping_timed_out, send_target,
};
use nest_ui::view::{EngineState, FilesReading, InFlight, MenuInput, Platform};
use tauri::ipc::Channel;
use tauri::{
    AppHandle, DragDropEvent, Manager, Runtime, State, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

use crate::actions;
use crate::commands::invite::Invite;
use crate::commands::setup;

/// The window's fixed label (and the only one its commands answer).
pub const LABEL: &str = WINDOW_LABEL;

/// Its page, from `ui/`.
const PAGE: &str = "main.html";

/// Tauri state of the main window (managed from the start, by `tray::create`).
#[derive(Default)]
pub struct MainWindow {
    inner: Mutex<Inner>,
    pings: Mutex<Pings>,
    /// Dropped files, sends, accepts and rejects (F-1). A drop not sent is
    /// forgotten when the window closes; sends, accepts and rejects that
    /// run on still report into the next window.
    files: Mutex<FileActions>,
    /// R-1: one rename at a time.
    renaming: InFlight,
    /// R-1: new names the reading may not show yet.
    renames: Mutex<Renames>,
    /// C-1: coordinator grants (waiting, running, lines).
    grants: Mutex<Grants>,
    /// C-1: one read of the waiting grants at a time.
    grants_reading: InFlight,
}

#[derive(Default)]
struct Inner {
    /// The open page's channel (set by `main_subscribe`).
    channel: Option<Channel<MainPush>>,
    /// The page to show (the menu row that opened the window).
    page: Option<Page>,
    /// The newest view (what Copy and Add read); only while a page listens.
    view: Option<MainView>,
    /// The reading it was built from (what Ping looks up).
    overview: Option<Overview>,
    /// The file lists it was built from (what Accept, Reject and Cancel
    /// look up).
    reading: FilesReading,
    /// The engine's receiving view it was built from (what "Show in folder"
    /// looks up).
    receive: Option<ReceiveView>,
    /// The view last sent through `channel`.
    sent: Option<MainView>,
    /// Whether the page reported it shows Add a device (`main_page`; a
    /// reload counts as leaving): the join flow lives while it does, the
    /// invite code while it does with the invite part.
    add: AddPage,
}

impl MainWindow {
    pub fn new() -> Self {
        Self::default()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bring the main window to the front on the page it shows, or open it on
/// `page` when it is not open (M-R3's Dock click and second start). Unlike
/// [`open_window`] it never switches pages: leaving the Add a device page
/// would drop the invite code shown there (M-R4).
pub fn show_window<R: Runtime>(app: &AppHandle<R>, page: Page) {
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    open_window(app, page);
}

/// Open the main window on `page`, or bring it to the front on that page
/// when it is open (one window only).
pub fn open_window<R: Runtime>(app: &AppHandle<R>, page: Page) {
    let Some(mw) = app.try_state::<MainWindow>() else {
        return;
    };
    if let Some(w) = app.get_webview_window(LABEL) {
        let channel = {
            let mut inner = lock(&mw.inner);
            inner.page = Some(page);
            inner.channel.clone()
        };
        if let Some(ch) = channel {
            let _ = ch.send(MainPush::Show { page });
        }
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    {
        let mut inner = lock(&mw.inner);
        *inner = Inner {
            page: Some(page),
            ..Inner::default()
        };
    }
    let built = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(PAGE.into()))
        .title(WINDOW_TITLE)
        .inner_size(880.0, 580.0)
        .min_inner_size(640.0, 420.0)
        .resizable(true)
        .focused(true)
        .build();
    match built {
        Ok(w) => {
            // A menu bar app is not active when its menu is clicked; bring
            // the new window to the front.
            let _ = w.set_focus();
            let handle = app.clone();
            w.on_window_event(move |event| match event {
                WindowEvent::Destroyed => {
                    if let Some(mw) = handle.try_state::<MainWindow>() {
                        *lock(&mw.inner) = Inner::default();
                        lock(&mw.pings).window_closed(Instant::now());
                        lock(&mw.files).window_closed();
                        lock(&mw.grants).window_closed();
                    }
                    // The invite code and the join flow go with the window.
                    add_page_left(&handle);
                }
                // Back in front: check the idle devices again, as when the
                // menu opens (same limits: once a minute per device, four
                // at a time), so an open window does not drift to
                // "Not checked".
                WindowEvent::Focused(true) => {
                    crate::tray::menu_opened(&handle);
                    read_grants(&handle);
                }
                WindowEvent::DragDrop(drag) => on_drag(&handle, drag),
                _ => {}
            });
        }
        Err(e) => eprintln!("Nestwork: cannot open the Nestwork window: {e}"),
    }
}

/// Files dragged over or dropped on the window (native event, in Rust).
/// A drop is kept; the page gets its names, then where it landed (F-2) and
/// sends it on from there.
fn on_drag<R: Runtime>(app: &AppHandle<R>, drag: &DragDropEvent) {
    let Some(mw) = app.try_state::<MainWindow>() else {
        return;
    };
    let mut dropped = None;
    let over = match drag {
        DragDropEvent::Enter { .. } | DragDropEvent::Over { .. } => true,
        DragDropEvent::Drop { paths, position } => {
            if let Some(id) = lock(&mw.files).stage(paths.clone()) {
                let scale = app
                    .get_webview_window(LABEL)
                    .and_then(|w| w.scale_factor().ok())
                    .unwrap_or(1.0);
                let (x, y) = drop_point(Platform::current(), position.x, position.y, scale);
                dropped = Some(MainPush::Dropped { drop: id, x, y });
            }
            // The view with the drop goes first, then where it landed.
            crate::tray::refresh(app);
            false
        }
        _ => false,
    };
    if matches!(drag, DragDropEvent::Over { .. }) {
        return;
    }
    let channel = lock(&mw.inner).channel.clone();
    if let Some(ch) = channel {
        let _ = ch.send(MainPush::Drag { over });
        if let Some(push) = dropped {
            let _ = ch.send(push);
        }
    }
}

/// Send the view for the menu's `input` to the page, if one listens and the
/// view changed. Called by the tray on every refresh (main thread).
pub fn publish<R: Runtime>(app: &AppHandle<R>, input: &MenuInput) {
    let Some(mw) = app.try_state::<MainWindow>() else {
        return;
    };
    // Sends follow Rayfish's lists while the window is closed too (F-2).
    if let Some(q) = input.files.queues() {
        lock(&mw.files).observe(q);
    }
    if lock(&mw.inner).channel.is_none() {
        return;
    }
    let now = Instant::now();
    let folder = downloads_dir().map(|d| d.display().to_string());
    let view = {
        let mut pings = lock(&mw.pings);
        pings.prune(input.engine.overview(), now);
        let files = lock(&mw.files);
        let mut view = MainView::build_with_files(input, &pings, &files, folder.as_deref(), now);
        lock(&mw.renames).apply(&mut view, input.engine.overview(), input.platform, now);
        lock(&mw.grants).apply(&mut view, input.engine.overview(), input.platform, now);
        view
    };
    let (send, invite_live) = {
        let mut inner = lock(&mw.inner);
        inner.overview = input.engine.overview().cloned();
        inner.reading = input.files.clone();
        inner.receive = match &input.engine {
            EngineState::Reachable(v) => v.receive.as_deref().cloned(),
            _ => None,
        };
        inner.view = Some(view.clone());
        let invite_live = inner
            .add
            .is_shown()
            .then(|| inner.add.invite_live(Some(view.add_mode())));
        let send = match &inner.channel {
            Some(ch) if inner.sent.as_ref() != Some(&view) => {
                let ch = ch.clone();
                inner.sent = Some(view.clone());
                Some(ch)
            }
            _ => None,
        };
        (send, invite_live)
    };
    // The Add page shows the invite part only while this view asks for it:
    // the invite code is dropped when it stops (before the page hears).
    if let Some(live) = invite_live {
        invite_follow(app, live);
    }
    if let Some(ch) = send {
        let _ = ch.send(MainPush::View {
            view: Box::new(view),
        });
    }
}

/// The line under the rename field for the text typed so far (R-1): the
/// name that would be saved, when it differs. Sends nothing.
#[tauri::command]
pub fn main_rename_preview<R: Runtime>(
    window: WebviewWindow<R>,
    name: String,
) -> Result<RenamePreview, String> {
    check_window(window.label())?;
    Ok(rename::preview(&name))
}

/// Rename this computer to `name` (folded in nest-ui) on every network it
/// is on (R-1). A second call while one runs is refused. The view shows the
/// new name at once; the reply says what happened, per network when one
/// kept its old name.
#[tauri::command]
pub async fn main_rename<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    name: String,
) -> Result<RenameView, String> {
    check_window(window.label())?;
    let Some(_slot) = state.renaming.try_start() else {
        return Err("A rename is already running.".to_owned());
    };
    let admin = app
        .try_state::<crate::tray::Shared<R>>()
        .map(|shared| shared.admin().clone())
        .ok_or_else(|| "Nestwork is still starting; try again.".to_owned())?;
    let done = rename::run(&admin, Platform::current(), &name).await?;
    lock(&state.renames).done(&done.name, &done.lines, Instant::now());
    crate::tray::refresh(&app);
    Ok(done.view)
}

/// Refuse a call from any window but the main window.
fn check_window(label: &str) -> Result<(), String> {
    if label == LABEL {
        Ok(())
    } else {
        Err("This window may not use the Nestwork window's commands.".to_owned())
    }
}

/// The page is ready: from now on it gets the view through `channel`
/// (a reload replaces the old one). Sends the page to show, then the view;
/// the idle devices are checked as when the menu opens.
#[tauri::command]
pub fn main_subscribe<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    channel: Channel<MainPush>,
) -> Result<(), String> {
    check_window(window.label())?;
    let (page, change) = {
        let mut inner = lock(&state.inner);
        inner.channel = Some(channel.clone());
        inner.sent = None;
        // A new page instance (a reload): the old one's Add page, invite
        // code and join flow are gone until the new one reports its page.
        (inner.page.unwrap_or(Page::Devices), inner.add.reloaded())
    };
    if change == AddChange::Left {
        add_page_left(&app);
    }
    let _ = channel.send(MainPush::Show { page });
    crate::tray::refresh(&app);
    crate::tray::menu_opened(&app);
    read_grants(&app);
    Ok(())
}

/// Make the device with this key a coordinator of `network` (C-1), in the
/// background. The page has asked the person first. The outcome comes with
/// the view; a second change while one runs is refused.
#[tauri::command]
pub fn main_make_coordinator<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
    network: String,
) -> Result<(), String> {
    coordinator_change(app, window, state, &device, &network, Op::Grant)
}

/// Drop a grant to the device with this key on `network` that waits for the
/// device to come online (C-1), in the background.
#[tauri::command]
pub fn main_cancel_coordinator<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
    network: String,
) -> Result<(), String> {
    coordinator_change(app, window, state, &device, &network, Op::Cancel)
}

fn coordinator_change<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: &str,
    network: &str,
    op: Op,
) -> Result<(), String> {
    check_window(window.label())?;
    let overview = lock(&state.inner).overview.clone();
    let target = lock(&state.grants).target(overview.as_ref(), device, network)?;
    let admin = app
        .try_state::<crate::tray::Shared<R>>()
        .map(|s| s.admin().clone())
        .ok_or_else(|| "Nestwork is still starting; try again.".to_owned())?;
    lock(&state.grants).start(target.clone(), op)?;
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // RayAdmin bounds each request (GRANT_TIMEOUT for the grant).
        let done = coordinator::run(&admin, &target, op).await;
        if let Some(mw) = handle.try_state::<MainWindow>() {
            lock(&mw.grants).finished(&target, done, Instant::now());
        }
        crate::tray::refresh(&handle);
        read_grants(&handle);
    });
    Ok(())
}

/// Read which coordinator grants wait, for every network this computer
/// coordinates (one read at a time; each request has the client's time
/// limit). A failed read changes nothing.
fn read_grants<R: Runtime>(app: &AppHandle<R>) {
    let Some(mw) = app.try_state::<MainWindow>() else {
        return;
    };
    let networks = Grants::networks_to_read(lock(&mw.inner).overview.as_ref());
    if networks.is_empty() {
        return;
    }
    let Some(slot) = mw.grants_reading.try_start() else {
        return;
    };
    let Some(admin) = app
        .try_state::<crate::tray::Shared<R>>()
        .map(|s| s.admin().clone())
    else {
        return;
    };
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let _slot = slot;
        for network in networks {
            let read = admin.coordinators(&network).await;
            if let Some(mw) = handle.try_state::<MainWindow>() {
                lock(&mw.grants).read_finished(&network, read);
            }
        }
        crate::tray::refresh(&handle);
    });
}

/// Ping the device with this key (a full endpoint id): [`PING_PROBES`]
/// probes in one Rayfish `Ping` request, in the background. A click while
/// that device's ping runs does nothing; a click while four run is refused
/// and the device says so. Results come with the view.
#[tauri::command]
pub fn main_ping<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
) -> Result<(), String> {
    check_window(window.label())?;
    let machine = {
        let inner = lock(&state.inner);
        ping_target(inner.overview.as_ref(), &device)?.clone()
    };
    // The lock is released before `refresh`, which runs at once on the main
    // thread (where this command runs) and reads the pings.
    let started = lock(&state.pings).start(&machine.endpoint_id, Instant::now());
    let ticket = match started {
        Ok(ticket) => ticket,
        Err(PingRefused::AlreadyRunning) => return Ok(()),
        // The device's ping area now says why.
        Err(PingRefused::TooMany) => {
            crate::tray::refresh(&app);
            return Ok(());
        }
    };
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let client = RayClient::from_env();
        let ping = client.ping_machine(&machine, PING_PROBES, PING_INTERVAL);
        // The client ends the exchange within the same limit; this one
        // bounds it whatever the client does.
        let result = match tokio::time::timeout(ping_limit(), ping).await {
            Ok(Ok(report)) => Ok(report),
            Ok(Err(e)) => Err(ping_error(&e)),
            Err(_) => Err(ping_timed_out()),
        };
        if let Some(mw) = handle.try_state::<MainWindow>() {
            lock(&mw.pings).finish(&machine.endpoint_id, ticket, result);
        }
        crate::tray::refresh(&handle);
    });
    Ok(())
}

/// Copy a device's `.ray` name (`what == "name"`) or IPv6 address
/// (`"ipv6"`; anything else is refused when the arguments are read) on its
/// network number `index`, exactly as the view shows it.
#[tauri::command]
pub async fn main_copy<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
    what: CopyKind,
    index: u32,
) -> Result<(), String> {
    check_window(window.label())?;
    let text = {
        let inner = lock(&state.inner);
        let view = inner
            .view
            .as_ref()
            .ok_or_else(|| "Nothing to copy yet.".to_owned())?;
        view.copy_text(&device, what, index as usize)?
    };
    actions::copy_text(text)
        .await
        .map_err(|_| "The clipboard could not be written.".to_owned())
}

/// The page shows `page` (a nav click, or the page the menu asked for):
/// remembered for a reload. Showing Add a device starts a fresh join flow,
/// and a fresh invite session when the view asks for the invite part
/// (`publish` follows that part from then on); leaving it drops them (the
/// invite code too).
#[tauri::command]
pub fn main_page<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    page: Page,
) -> Result<(), String> {
    check_window(window.label())?;
    let (change, invite_live) = {
        let mut inner = lock(&state.inner);
        inner.page = Some(page);
        let change = inner.add.page(page);
        let mode = inner.view.as_ref().map(MainView::add_mode);
        (change, inner.add.invite_live(mode))
    };
    match change {
        AddChange::Shown => {
            invite_follow(&app, invite_live);
            setup::add_page(&app, true);
        }
        AddChange::Left => add_page_left(&app),
        AddChange::Same => {}
    }
    Ok(())
}

/// Open (`live`) or drop the Add page's invite session.
fn invite_follow<R: Runtime>(app: &AppHandle<R>, live: bool) {
    if let Some(invite) = app.try_state::<Invite>() {
        invite.page(live);
    }
}

/// Drop the Add page's invite code and join flow (page left or reloaded,
/// window gone).
fn add_page_left<R: Runtime>(app: &AppHandle<R>) {
    invite_follow(app, false);
    setup::add_page(app, false);
}

/// The window's Connected switch: `up` is the state asked for. Runs the
/// menu's own toggle when the window's last view lets the switch be clicked
/// and `up` is the other state; otherwise (greyed, a click already running,
/// already in that state) nothing happens, as in the menu.
#[tauri::command]
pub fn main_connect<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    up: bool,
) -> Result<(), String> {
    check_window(window.label())?;
    let allowed = lock(&state.inner)
        .view
        .as_ref()
        .is_some_and(|v| v.switch_allows(up));
    if allowed {
        // Main thread (a sync command), as the menu's click.
        crate::tray::set_connected(&app, up);
    }
    Ok(())
}

/// Send the files of drop `drop` to the device with this key (a full
/// endpoint id, not this computer), one after the other in the
/// background, each through `RayAdmin::send_file` (its own checks and time
/// limit). The drop is gone once taken; each file's outcome comes with the
/// view.
#[tauri::command]
pub fn main_send_files<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
    drop: u64,
) -> Result<(), String> {
    check_window(window.label())?;
    let (machine, floor) = {
        let inner = lock(&state.inner);
        let machine = send_target(inner.overview.as_ref(), &device)?.clone();
        (machine, transfer_floor(&inner.reading))
    };
    let admin = app
        .try_state::<crate::tray::Shared<R>>()
        .map(|s| s.admin().clone())
        .ok_or_else(|| "Nestwork is still starting; try again.".to_owned())?;
    let jobs = {
        let mut files = lock(&state.files);
        let paths = files.take_staged(drop)?;
        let name = machine.display_name();
        paths
            .into_iter()
            .map(|p| {
                let ticket = files.send_started(&machine.endpoint_id, &name, &p, floor);
                (p, ticket)
            })
            .collect::<Vec<_>>()
    };
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        for (path, ticket) in jobs {
            let result = admin
                .send_file(&machine.endpoint_id, &path)
                .await
                .map_err(|e| e.to_string());
            if let Some(mw) = handle.try_state::<MainWindow>() {
                lock(&mw.files).send_finished(ticket, result);
            }
            crate::tray::refresh(&handle);
            crate::tray::files_changed(&handle);
        }
    });
    Ok(())
}

/// Forget drop `drop` without sending it.
#[tauri::command]
pub fn main_clear_drop<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    drop: u64,
) -> Result<(), String> {
    check_window(window.label())?;
    lock(&state.files).clear_staged(drop);
    crate::tray::refresh(&app);
    Ok(())
}

/// Accept the waiting file `id` into the user's Downloads folder.
#[tauri::command]
pub fn main_accept_file<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    id: u64,
) -> Result<(), String> {
    decide(app, window, state, id, Decision::Accept)
}

/// Reject the waiting file `id` (it is not fetched; the sender is not told).
#[tauri::command]
pub fn main_reject_file<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    id: u64,
) -> Result<(), String> {
    decide(app, window, state, id, Decision::Reject)
}

/// Accept or reject offer `id`, listed as waiting by the last reading, in
/// the background; the outcome comes with the view.
fn decide<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    id: u64,
    what: Decision,
) -> Result<(), String> {
    check_window(window.label())?;
    let (name, what) = {
        let inner = lock(&state.inner);
        let what = decision_for(what, inner.receive.as_ref(), id);
        (waiting_target(&inner.reading, id)?, what)
    };
    let folder = match what {
        Decision::Accept => Some(downloads_dir().ok_or_else(|| {
            "Nestwork cannot find your home folder, so it cannot accept files.".to_owned()
        })?),
        Decision::Reject | Decision::Cancel => None,
    };
    let admin = app
        .try_state::<crate::tray::Shared<R>>()
        .map(|s| s.admin().clone())
        .ok_or_else(|| "Nestwork is still starting; try again.".to_owned())?;
    lock(&state.files).decision_started(id, what)?;
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        match folder {
            Some(folder) => {
                let result = admin
                    .accept_file_watched(id, &folder, nest_core::ray::transfer::ACCEPT_WAIT)
                    .await;
                // Still arriving: the engine marks it as downloaded when
                // Rayfish lists it saved (review F-2 r1 #1).
                let followed = match &result {
                    Ok((Accepted::Receiving | Accepted::Saved { file: None, .. }, watch)) => {
                        Some(follow(watch.clone()).await)
                    }
                    _ => None,
                };
                let result = result.map(|(a, _)| a).map_err(|e| e.to_string());
                if let Some(mw) = handle.try_state::<MainWindow>() {
                    let shown = folder.display().to_string();
                    lock(&mw.files).accept_finished(id, &name, &shown, result, followed);
                }
            }
            // F-3: through the engine, which marks it first.
            None if what == Decision::Cancel => {
                let paths = Paths::from_env().ok();
                let result = cancel_queued(paths.as_ref(), &admin, id)
                    .await
                    .map_err(|e| e.to_string());
                if let Some(mw) = handle.try_state::<MainWindow>() {
                    lock(&mw.files).offer_cancel_finished(id, &name, result);
                }
            }
            None => {
                let result = admin.reject_file(id).await.map_err(|e| e.to_string());
                if let Some(mw) = handle.try_state::<MainWindow>() {
                    lock(&mw.files).reject_finished(id, &name, result);
                }
            }
        }
        crate::tray::refresh(&handle);
        crate::tray::files_changed(&handle);
    });
    Ok(())
}

/// Hand a receive still running to the engine (`FilesWatch`); false when
/// no engine follows it.
async fn follow(watch: nest_core::ray::transfer::AcceptWatch) -> bool {
    let Ok(paths) = Paths::from_env() else {
        return false;
    };
    nest_core::control::ControlClient::new(&paths)
        .files_watch(watch)
        .await
        .unwrap_or(false)
}

/// Cancel transfer `id` (the last reading lists it as a send from here,
/// offered or moving, or (F-3) a receive that is moving) in the background:
/// Rayfish stops a send or removes it from the queue; a receive is stopped
/// and its offer rejected (decision F-3). The outcome comes with the view.
#[tauri::command]
pub fn main_cancel_transfer<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    id: u64,
) -> Result<(), String> {
    check_window(window.label())?;
    let name = cancel_target(&lock(&state.inner).reading, id)?;
    let admin = app
        .try_state::<crate::tray::Shared<R>>()
        .map(|s| s.admin().clone())
        .ok_or_else(|| "Nestwork is still starting; try again.".to_owned())?;
    lock(&state.files).cancel_started(id)?;
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let paths = Paths::from_env().ok();
        let result = cancel_file(paths.as_ref(), &admin, id)
            .await
            .map_err(|e| e.to_string());
        if let Some(mw) = handle.try_state::<MainWindow>() {
            lock(&mw.files).cancel_finished(id, &name, result);
        }
        crate::tray::refresh(&handle);
        crate::tray::files_changed(&handle);
    });
    Ok(())
}

/// The Files page's "Require approval" switch (F-2): `on` is the state
/// asked for. The running engine saves it and checks again at once; with no
/// engine the setting is saved for its next start. Shown at once; the
/// engine's view confirms it.
#[tauri::command]
pub fn main_files_approval<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    on: bool,
) -> Result<(), String> {
    check_window(window.label())?;
    lock(&state.files).approval_started(on, Instant::now());
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = match Paths::from_env() {
            Ok(paths) => set_require_approval(&paths, on)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = &result {
            crate::logs::error(format_args!("cannot set Require approval: {e}"));
        }
        if let Some(mw) = handle.try_state::<MainWindow>() {
            lock(&mw.files).approval_finished(on, result);
        }
        crate::tray::refresh(&handle);
    });
    Ok(())
}

/// "Show in folder" for received file `seq` of the engine's view: selects
/// it in Finder (`/usr/bin/open -R`) or File Explorer (`explorer.exe
/// /select,`). Never opens or runs it; the path is checked first
/// (`files::reveal_target`: a regular file, not a link, directly in the
/// user's Downloads). A second click within 2 s is ignored.
#[tauri::command]
pub async fn main_show_file<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    seq: u64,
) -> Result<(), String> {
    check_window(window.label())?;
    let receive = lock(&state.inner).receive.clone();
    if !lock(&state.files).show_folder(Instant::now()) {
        return Ok(());
    }
    let folder =
        downloads_dir().ok_or_else(|| "Nestwork cannot find your home folder.".to_owned())?;
    tauri::async_runtime::spawn_blocking(move || {
        let file = reveal_target(receive.as_ref(), seq, &folder)?;
        reveal_file(&file)
    })
    .await
    .map_err(|_| "The folder could not be opened.".to_owned())?
}

/// Open the folder accepted files go to (the user's Downloads) in Finder or
/// File Explorer. Opens a folder only: never a received file, never a path
/// from Rayfish or a peer. A second click within 2 s is ignored
/// (`FileActions::show_folder`).
#[tauri::command]
pub async fn main_show_folder<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
) -> Result<(), String> {
    check_window(window.label())?;
    if !lock(&state.files).show_folder(Instant::now()) {
        return Ok(());
    }
    let folder =
        downloads_dir().ok_or_else(|| "Nestwork cannot find your home folder.".to_owned())?;
    tauri::async_runtime::spawn_blocking(move || open_folder(&folder))
        .await
        .map_err(|_| "The folder could not be opened.".to_owned())?
}

/// How long opening the folder may take.
const OPEN_FOLDER_DEADLINE: Duration = Duration::from_secs(5);

/// Open `folder` (a directory, checked) with the system's file manager:
/// `/usr/bin/open <folder>` on macOS, `<SystemRoot>\explorer.exe <folder>`
/// on Windows. Blocking; waits at most [`OPEN_FOLDER_DEADLINE`].
fn open_folder(folder: &Path) -> Result<(), String> {
    use std::process::Command;
    if !folder.is_dir() {
        return Err(
            "Your Downloads folder does not exist yet; Rayfish creates it when it saves a file."
                .to_owned(),
        );
    }
    let mut command = Command::new(folder_opener());
    command.arg(folder);
    run_opener(command)
}

/// Select `file` (checked by `files::reveal_target`) in Finder or File
/// Explorer: `/usr/bin/open -R <file>` (reveals, never opens) on macOS,
/// `explorer.exe /select,"<file>"` on Windows. Blocking.
fn reveal_file(file: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new(folder_opener());
    #[cfg(target_os = "macos")]
    command.arg("-R").arg(file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer.exe parses its own command line: `/select,"<path>"` as
        // one raw argument. A Windows file name cannot hold `"`; refuse one
        // anyway so the quoting cannot be broken.
        let text = file
            .to_str()
            .filter(|t| !t.contains('"'))
            .ok_or_else(|| "That file name cannot be shown.".to_owned())?;
        command.raw_arg(format!("/select,\"{text}\""));
    }
    run_opener(command)
}

/// Start Finder's `open` or File Explorer and wait for it at most
/// [`OPEN_FOLDER_DEADLINE`] (blocking).
fn run_opener(mut command: std::process::Command) -> Result<(), String> {
    use std::process::Stdio;
    let failed = || "The folder could not be opened.".to_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed())?;
    let end = Instant::now() + OPEN_FOLDER_DEADLINE;
    loop {
        match child.try_wait() {
            // explorer.exe exits 1 when it handed the folder to a running
            // Explorer; only a start counts on Windows.
            Ok(Some(status)) if status.success() || cfg!(windows) => return Ok(()),
            Ok(Some(_)) => return Err(failed()),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                // Still running: leave it (Explorer may keep it); reap later.
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            Err(_) => return Err(failed()),
        }
    }
}

#[cfg(target_os = "macos")]
fn folder_opener() -> PathBuf {
    PathBuf::from("/usr/bin/open")
}

#[cfg(windows)]
fn folder_opener() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("explorer.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPABILITY: &str = include_str!("../../capabilities/main.json");
    const BUILD_RS: &str = include_str!("../../build.rs");
    const MOD_RS: &str = include_str!("mod.rs");
    const HTML: &str = include_str!("../../ui/main.html");
    const JS: &str = include_str!("../../ui/main.js");
    const COMMANDS: [&str; 17] = [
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

    /// The Add a device page's invite commands (`commands/invite.rs`).
    const INVITE_COMMANDS: [&str; 6] = [
        "invite_networks",
        "invite_list",
        "invite_create",
        "invite_qr",
        "invite_copy",
        "invite_revoke",
    ];
    /// The setup flow's commands the Add a device page uses on no network
    /// (`commands/setup.rs`); never `setup_close`.
    const SETUP_COMMANDS: [&str; 7] = [
        "setup_view",
        "setup_check",
        "setup_rayfish",
        "setup_create",
        "setup_join",
        "setup_engine",
        "setup_open_rayfish",
    ];
    const ADD_JS: &str = include_str!("../../ui/add.js");

    fn permission(command: &str) -> String {
        format!("allow-{}", command.replace('_', "-"))
    }

    /// The SVG namespace name the chart is made in: an identifier, never
    /// loaded.
    const SVG_NS: &str = "http://www.w3.org/2000/svg";

    #[test]
    fn only_the_main_window_may_call() {
        assert!(check_window("main").is_ok());
        for other in ["invite", "approvals", "setup", "join", "", "main2", "Main"] {
            assert!(check_window(other).is_err(), "{other:?}");
        }
    }

    /// The capability grants exactly our seventeen commands and the Add page's
    /// invite and setup-flow commands, to our window only; each is in
    /// `APP_COMMANDS` and the handler.
    #[test]
    fn capability_is_scoped_to_this_window_and_these_commands() {
        let compact: String = CAPABILITY.split_whitespace().collect();
        assert!(compact.contains(r#""windows":["main"]"#), "{CAPABILITY}");
        let list = CAPABILITY
            .split_once(r#""permissions""#)
            .and_then(|(_, rest)| rest.split_once('['))
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| list)
            .expect("permissions list");
        let granted: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let want: Vec<String> = COMMANDS
            .iter()
            .chain(&INVITE_COMMANDS)
            .chain(&SETUP_COMMANDS)
            .map(|c| permission(c))
            .collect();
        assert_eq!(granted, want, "no other permission, no core:/plugin grants");
        assert!(!CAPABILITY.contains("allow-setup-close"));
        for (module, commands) in [
            ("main_window", &COMMANDS[..]),
            ("invite", &INVITE_COMMANDS[..]),
            ("setup", &SETUP_COMMANDS[..]),
        ] {
            for c in commands {
                assert!(
                    BUILD_RS.contains(&format!("\"{c}\"")),
                    "{c} missing from APP_COMMANDS"
                );
                assert!(
                    MOD_RS.contains(&format!("{module}::{c}")),
                    "{c} missing from the handler"
                );
            }
        }
        // The Invite and Join windows are gone (M-R4): no command opens
        // another window from this page.
        assert!(!BUILD_RS.contains("main_add_device"));
        assert!(!MOD_RS.contains("main_add_device"));
    }

    /// No other window's capability grants these commands, or the invite
    /// commands; only the Setup window shares the setup flow's.
    #[test]
    fn no_other_capability_grants_them() {
        for other in [
            include_str!("../../capabilities/default.json"),
            include_str!("../../capabilities/approvals.json"),
            include_str!("../../capabilities/setup.json"),
        ] {
            assert!(!other.contains("allow-main-"), "{other}");
            assert!(!other.contains("allow-invite-"), "{other}");
            assert!(!other.contains(r#""main""#), "{other}");
        }
    }

    /// Page rules: no inline script or style (CSP `default-src 'self'`), no
    /// remote URL, peer text only through `textContent`.
    #[test]
    fn page_follows_the_webview_rules() {
        assert!(HTML.contains(r#"<script src="main.js"></script>"#));
        assert!(HTML.contains(r#"content="default-src 'self'""#));
        assert!(!HTML.contains("<script>"), "no inline script");
        assert!(!HTML.contains("<style"), "no inline style");
        assert!(!HTML.contains("style="), "no style attributes");
        assert!(HTML.contains(r#"<script src="add.js"></script>"#));
        let js = format!("{}\n{}", JS.replace(SVG_NS, ""), ADD_JS);
        for page in [HTML, js.as_str()] {
            assert!(
                !page.contains("http:") && !page.contains("https:"),
                "no remote URL"
            );
        }
        for sink in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
            "setAttribute('style'",
            "setAttribute('on",
            ".style.",
            "Function(",
            ".href",
            ".src",
        ] {
            assert!(!js.contains(sink), "{sink}");
        }
        for c in COMMANDS
            .iter()
            .chain(&INVITE_COMMANDS)
            .chain(&SETUP_COMMANDS)
        {
            assert!(js.contains(&format!("'{c}'")), "{c} not used by the page");
        }
        // The Connected switch sends on/off only.
        assert!(JS.contains("invoke('main_connect', { up: "), "{JS}");
        // So does the Require approval switch (F-2).
        assert!(JS.contains("invoke('main_files_approval', { on: "), "{JS}");
        // R-1: an empty name for the new device means Rayfish's default,
        // the device's own name (a random word when it has none, e.g. a
        // phone); the label still says the field is optional.
        assert!(
            HTML.contains(
                r#"id="inv-hostname" type="text" maxlength="63" placeholder="Its device name""#
            ),
            "{HTML}"
        );
        assert!(
            HTML.contains(r#"Name for the new device <span class="optional">(optional)</span>"#)
        );
        // Rename (R-1) sends the typed text only: no device key. The field
        // takes as much as Rust does.
        assert!(JS.contains("invoke('main_rename', { name: "), "{JS}");
        assert!(
            JS.contains(&format!(
                "input.maxLength = {};",
                nest_ui::view::main_window::rename::MAX_TYPED_LEN
            )),
            "{JS}"
        );
        assert!(
            JS.contains("invoke('main_rename_preview', { name: "),
            "{JS}"
        );
        // C-1: a device key and a shown network name only, and only after
        // the dialog; the dialog says it cannot be undone (Rust's text).
        assert!(
            JS.contains("invoke(cmd, { device: key, network: network })"),
            "{JS}"
        );
        assert!(JS.contains("coordinatorCall('main_make_coordinator', asked.key, asked.network)"));
        assert!(HTML.contains(r#"<dialog id="confirm""#), "{HTML}");
        assert!(HTML.contains(
            r#"<button id="confirm-ok" class="primary" type="button">Make coordinator</button>"#
        ));
        assert!(JS.contains("'main_make_coordinator'") && JS.contains("'main_cancel_coordinator'"));
        // The focus starts on Cancel: a stray Enter cannot hand over a key.
        assert!(JS.contains("byId('confirm-cancel').focus();"), "{JS}");
        assert!(!JS.contains("byId('confirm-ok').focus()"), "{JS}");
    }
}
