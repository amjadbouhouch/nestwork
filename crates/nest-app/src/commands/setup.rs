//! Setup flow commands (S-M6, High review: invite code input, the admin
//! prompt, webview → Rust boundary): the Setup window's, and since M-R4 the
//! main window's Add a device page's when this computer is on no network
//! (it replaced the Join window).
//!
//! - The flow is `nest_ui::setup::flow` (pure, tested there); this file runs
//!   the steps it asks for: detection (S-M3), the admin prompt
//!   (`privileged::run`), `create_network` / `join` (`RayAdmin`), and the
//!   engine LaunchAgent (S-M4 `install_engine`).
//! - Every command checks the calling window's label (`setup` or `main`) on
//!   top of the capability, and refuses any other window. String arguments
//!   are capped before use; the invite code is decoded in Rust, never
//!   echoed, never logged (`flow::join`). Replies are a [`View`] whose texts
//!   are cleaned lines.
//! - The admin prompt runs only from `setup_rayfish`, which the page calls on
//!   a button click; the mode comes from the flow, never from the page.
//! - Create and Join run in their own task: closing the window does not stop
//!   them. A result for a window that was closed (or closed and opened
//!   again) is dropped; the menu shows the new network from the engine's
//!   Watch. The Add a device page's flow exists only while the page is
//!   shown ([`add_page`]: made when it is shown, dropped when it is left or
//!   the main window is destroyed); a call from `main` without it is
//!   refused ([`PAGE_CLOSED`]) and makes none, also for the reply of a step
//!   that ran on after the page was left.
//! - Windows (X-WA1): the same flow and commands. The host has no Rayfish
//!   install facts and no admin step yet (X-WA2; the admin step fails with a
//!   line naming the installer's `-WithRayfish`), and its engine step starts
//!   the engine the app hosts (`engine_host.rs`). The menu offers no setup
//!   rows on Windows; the Add a device page runs the flow there.

use std::collections::HashMap;
use std::future::Future;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

use nest_core::ray::model::clean_message;
use nest_core::ray::mutate::RayAdmin;
use nest_ui::install::{InstallError, Mode};
use nest_ui::setup::flow::{
    self, Busy, Entry, Flow, MAX_CODE_INPUT, MAX_NAME_INPUT, MenuTarget, Task, View,
};
use nest_ui::setup::{self, ProbePaths, RayProbe, Refusal, SetupFacts};
use nest_ui::view::OpenKind;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

#[cfg(target_os = "macos")]
use crate::agents::{Agents, current_exe};

/// The Setup window's page.
const PAGE: &str = "setup.html";

/// Reply to a call from any other window.
const REFUSED: &str = "This window may not use the setup commands.";

/// Reply to a call from the main window while its Add a device page is not
/// shown (or was left before the reply was ready).
const PAGE_CLOSED: &str = "The Add a device page is not open.";

/// Rayfish.app (plan §1.1); opened with `/usr/bin/open`, no other input.
#[cfg(target_os = "macos")]
const RAYFISH_APP: &str = "/Applications/Rayfish.app";
#[cfg(target_os = "macos")]
const OPEN: &str = "/usr/bin/open";
/// `open` returns once Launch Services took the request.
#[cfg(target_os = "macos")]
const OPEN_DEADLINE: Duration = Duration::from_secs(10);

/// Windows: the admin step is the installer's until X-WA2.
#[cfg(windows)]
const NO_ADMIN_STEP: &str = "the app does not install Rayfish on Windows yet; \
     run the Nestwork installer again with -WithRayfish";

// ---------------------------------------------------------------------------
// Commands (the webview boundary)

type Reply = Result<View, String>;

/// The core for a calling window, or [`REFUSED`].
fn core_for<R: Runtime>(window: &WebviewWindow<R>) -> Result<Core<SystemHost>, String> {
    Entry::of_label(window.label()).ok_or_else(|| REFUSED.to_owned())?;
    Ok(core(window.app_handle()))
}

/// The window as it is now (no detection).
#[tauri::command]
pub async fn setup_view<R: Runtime>(window: WebviewWindow<R>) -> Reply {
    core_for(&window)?.view(window.label())
}

/// Detect Rayfish again ("Check again"; also the first call of the page).
#[tauri::command]
pub async fn setup_check<R: Runtime>(window: WebviewWindow<R>) -> Reply {
    core_for(&window)?.check(window.label()).await
}

/// Run the admin step the screen shows (a button click).
#[tauri::command]
pub async fn setup_rayfish<R: Runtime>(window: WebviewWindow<R>) -> Reply {
    core_for(&window)?.rayfish(window.label()).await
}

/// Create a network named `name`.
#[tauri::command]
pub async fn setup_create<R: Runtime>(window: WebviewWindow<R>, name: String) -> Reply {
    core_for(&window)?.create(window.label(), name).await
}

/// Join with the invite `code` the user pasted.
#[tauri::command]
pub async fn setup_join<R: Runtime>(window: WebviewWindow<R>, code: String) -> Reply {
    core_for(&window)?.join(window.label(), code).await
}

/// "Try again" on a failed engine step.
#[tauri::command]
pub async fn setup_engine<R: Runtime>(window: WebviewWindow<R>) -> Reply {
    core_for(&window)?.engine(window.label()).await
}

/// "Open Rayfish" (Rayfish.app mode).
#[tauri::command]
pub async fn setup_open_rayfish<R: Runtime>(window: WebviewWindow<R>) -> Reply {
    core_for(&window)?.open_rayfish(window.label()).await
}

/// "Close" on the last screen of the Setup window (never the main window,
/// whose page has no Close).
#[tauri::command]
pub async fn setup_close<R: Runtime>(window: WebviewWindow<R>) -> Result<(), String> {
    close_allowed(window.label())?;
    window
        .close()
        .map_err(|_| "The window could not be closed.".to_owned())
}

// ---------------------------------------------------------------------------
// Menu rows and windows

/// A setup-family menu row (`windows::open`).
pub fn open<R: Runtime>(app: &AppHandle<R>, kind: OpenKind) {
    match flow::menu_target(kind) {
        MenuTarget::Window(entry) => show_window(app, entry),
        MenuTarget::OpenRayfishApp => {
            std::thread::spawn(|| {
                if let Err(e) = open_rayfish_app() {
                    crate::logs::error(e);
                }
            });
        }
        MenuTarget::RestartEngine => crate::tray::restart_engine(app),
        MenuTarget::Other => {}
    }
}

/// The main window's Add a device page was shown (`true`: a fresh flow) or
/// left, or the window destroyed (`false`: the flow is dropped; a step still
/// running finishes, its result is not shown).
pub fn add_page<R: Runtime>(app: &AppHandle<R>, shown: bool) {
    if shown {
        core(app).opened(Entry::AddDevice);
    } else if let Some(core) = app.try_state::<Core<SystemHost>>() {
        // Nothing to drop when no flow ever ran (no state made on close).
        core.closed(Entry::AddDevice);
    }
}

/// Focus the window for `entry`, or create it with a fresh flow. Its flow
/// is dropped when the window is destroyed.
fn show_window<R: Runtime>(app: &AppHandle<R>, entry: Entry) {
    if let Some(w) = app.get_webview_window(entry.label()) {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let core = core(app);
    core.opened(entry);
    let built = WebviewWindowBuilder::new(app, entry.label(), WebviewUrl::App(PAGE.into()))
        .title(entry.title())
        .inner_size(460.0, 420.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .center()
        .build();
    match built {
        Ok(w) => {
            let on_close = core.clone();
            w.on_window_event(move |event| {
                if let tauri::WindowEvent::Destroyed = event {
                    on_close.closed(entry);
                }
            });
            let _ = w.set_focus();
        }
        Err(e) => {
            core.closed(entry);
            crate::logs::error(format_args!(
                "cannot open the {} window: {}",
                entry.label(),
                clean_message(&e.to_string())
            ));
        }
    }
}

/// The app's setup core (Tauri state, created on first use).
fn core<R: Runtime>(app: &AppHandle<R>) -> Core<SystemHost> {
    if let Some(c) = app.try_state::<Core<SystemHost>>() {
        return c.inner().clone();
    }
    let admin = RayAdmin::from_env();
    app.manage(Core::new(SystemHost::new(&admin), admin));
    app.state::<Core<SystemHost>>().inner().clone()
}

/// "Restart engine" (menu): stop the engine LaunchAgent if loaded, then
/// install and load it again for this executable (S-M4). `repair` alone
/// rewrites only a plist that names another exe, so it cannot restart an
/// engine whose plist is current, nor create a missing one. Blocking.
#[cfg(target_os = "macos")]
pub fn restart_engine() -> Result<(), String> {
    let exe = current_exe().map_err(|e| format!("cannot find this app: {e}"))?;
    let agents = Agents::for_user().map_err(|e| clean_message(&e.to_string()))?;
    agents
        .remove_engine()
        .and_then(|()| agents.install_engine(&exe))
        .map_err(|e| clean_message(&e.to_string()))
}

/// "Restart engine" (menu), Windows: start the engine the app hosts now
/// when it does not answer, and wait for it (`engine_host::restart`).
/// Blocking.
#[cfg(windows)]
pub fn restart_engine() -> Result<(), String> {
    crate::engine_host::restart()
}

/// Rayfish.app is macOS only (the menu never offers it on Windows).
#[cfg(windows)]
fn open_rayfish_app() -> Result<(), String> {
    Err("Rayfish has no app on Windows.".to_owned())
}

/// Open Rayfish.app with Launch Services. Blocking; bounded.
#[cfg(target_os = "macos")]
fn open_rayfish_app() -> Result<(), String> {
    let failed = || "Rayfish could not be opened.".to_owned();
    let mut child = Command::new(OPEN)
        .arg(RAYFISH_APP)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed())?;
    let end = Instant::now() + OPEN_DEADLINE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(failed()),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Host: what the flow's steps do on this Mac

/// The blocking work behind the steps. [`SystemHost`] in the app; a fake in
/// tests. Every method runs on a blocking thread.
pub trait Host: Send + Sync + 'static {
    /// S-M3's facts (file checks, `plutil`) with this probe.
    fn facts(&self, probe: RayProbe, refusal: Option<Refusal>) -> SetupFacts;
    /// The admin prompt (`privileged::run`).
    fn privileged(&self, mode: Mode) -> Result<String, InstallError>;
    /// Install or repair the engine LaunchAgent (S-M4). One clean line on error.
    fn install_engine(&self) -> Result<(), String>;
    fn open_rayfish_app(&self) -> Result<(), String>;
}

/// The real host.
pub struct SystemHost {
    paths: ProbePaths,
}

impl SystemHost {
    fn new(admin: &RayAdmin) -> Self {
        // Windows: no uid; the probe paths are not used there (`facts`).
        #[cfg(target_os = "macos")]
        let uid = rustix::process::getuid().as_raw();
        #[cfg(windows)]
        let uid = 0;
        SystemHost {
            paths: flow::probe_paths(admin.client().socket(), admin.socket_owner(), uid),
        }
    }
}

impl Host for SystemHost {
    #[cfg(target_os = "macos")]
    fn facts(&self, probe: RayProbe, refusal: Option<Refusal>) -> SetupFacts {
        setup::gather(&self.paths, probe, refusal)
    }

    /// Windows: only the `Status` read (no service or app facts until
    /// X-WA2); `ray_proto::ipc::connect()` already checked the pipe's owner.
    #[cfg(windows)]
    fn facts(&self, probe: RayProbe, refusal: Option<Refusal>) -> SetupFacts {
        let _ = &self.paths;
        SetupFacts {
            app_installed: false,
            service: None,
            socket: setup::SocketFact::Missing,
            probe,
            refusal,
            arch: setup::Arch::current(),
        }
    }

    #[cfg(target_os = "macos")]
    fn privileged(&self, mode: Mode) -> Result<String, InstallError> {
        crate::privileged::run(mode, rustix::process::getuid().as_raw())
    }

    #[cfg(windows)]
    fn privileged(&self, _mode: Mode) -> Result<String, InstallError> {
        Err(InstallError::Spawn(NO_ADMIN_STEP.to_owned()))
    }

    #[cfg(target_os = "macos")]
    fn install_engine(&self) -> Result<(), String> {
        let exe = current_exe().map_err(|e| format!("cannot find this app: {e}"))?;
        Agents::for_user()
            .and_then(|a| a.install_engine(&exe))
            .map_err(|e| clean_message(&e.to_string()))
    }

    /// Windows: the engine the app hosts answers, or is started now.
    #[cfg(windows)]
    fn install_engine(&self) -> Result<(), String> {
        crate::engine_host::restart().map_err(|e| clean_message(&e))
    }

    fn open_rayfish_app(&self) -> Result<(), String> {
        open_rayfish_app()
    }
}

// ---------------------------------------------------------------------------
// Core

/// One window's flow; `id` tells a reopened window from the one before.
struct Slot {
    id: u64,
    flow: Flow,
}

/// The flows of the open windows and what their steps use. Cheap to clone.
pub struct Core<H: Host> {
    inner: Arc<Inner<H>>,
}

impl<H: Host> Clone for Core<H> {
    fn clone(&self) -> Self {
        Core {
            inner: self.inner.clone(),
        }
    }
}

struct Inner<H> {
    host: H,
    admin: RayAdmin,
    flows: Mutex<HashMap<Entry, Slot>>,
    next_id: AtomicU64,
    /// Create/Join tasks that ran to the end (tests: a closed window does
    /// not stop one).
    #[cfg(test)]
    finished: AtomicU64,
}

/// `setup_close` closes the Setup window only, never the main window.
fn close_allowed(label: &str) -> Result<(), String> {
    match entry_of(label)? {
        Entry::Setup => Ok(()),
        Entry::AddDevice => Err(REFUSED.to_owned()),
    }
}

fn entry_of(label: &str) -> Result<Entry, String> {
    Entry::of_label(label).ok_or_else(|| REFUSED.to_owned())
}

impl<H: Host> Core<H> {
    pub fn new(host: H, admin: RayAdmin) -> Self {
        Core {
            inner: Arc::new(Inner {
                host,
                admin,
                flows: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
                #[cfg(test)]
                finished: AtomicU64::new(0),
            }),
        }
    }

    /// A window for `entry` opened: a fresh flow.
    pub fn opened(&self, entry: Entry) {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        self.flows().insert(
            entry,
            Slot {
                id,
                flow: Flow::new(entry),
            },
        );
    }

    /// The window for `entry` is gone: its flow too.
    pub fn closed(&self, entry: Entry) {
        self.flows().remove(&entry);
    }

    fn flows(&self) -> std::sync::MutexGuard<'_, HashMap<Entry, Slot>> {
        self.inner.flows.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `f` on the window's current flow. The Setup window's is made when
    /// missing (its window is open: only it may call); the Add a device
    /// page's only by [`Core::opened`] (the page is shown): without it the
    /// call is refused with [`PAGE_CLOSED`] and nothing is made, so a reply
    /// built after the page was left does not bring the flow back.
    fn current<T>(&self, entry: Entry, f: impl FnOnce(&mut Slot) -> T) -> Result<T, String> {
        let mut flows = self.flows();
        if entry == Entry::AddDevice && !flows.contains_key(&entry) {
            return Err(PAGE_CLOSED.to_owned());
        }
        let slot = flows.entry(entry).or_insert_with(|| Slot {
            id: self.inner.next_id.fetch_add(1, Ordering::Relaxed),
            flow: Flow::new(entry),
        });
        Ok(f(slot))
    }

    /// `f` on the flow `id`, if that window is still open.
    fn same<T>(&self, entry: Entry, id: u64, f: impl FnOnce(&mut Flow) -> T) -> Option<T> {
        let mut flows = self.flows();
        flows
            .get_mut(&entry)
            .filter(|s| s.id == id)
            .map(|s| f(&mut s.flow))
    }

    fn view_of(&self, entry: Entry) -> Reply {
        self.current(entry, |s| s.flow.view())
    }

    /// Start `busy` on the window's flow: its id, or `None` when a step
    /// already runs (a double click).
    fn begin(&self, entry: Entry, busy: Busy) -> Result<Option<u64>, String> {
        self.current(entry, |s| s.flow.begin(busy).then_some(s.id))
    }

    pub fn view(&self, label: &str) -> Reply {
        self.view_of(entry_of(label)?)
    }

    pub async fn check(&self, label: &str) -> Reply {
        let entry = entry_of(label)?;
        if let Some(id) = self.begin(entry, Busy::Checking)? {
            self.detect(entry, id).await;
            self.same(entry, id, Flow::end);
            self.run_tasks(entry, id).await;
        }
        self.view_of(entry)
    }

    pub async fn rayfish(&self, label: &str) -> Reply {
        let entry = entry_of(label)?;
        let started = self.current(entry, |s| {
            let mode = s.flow.privileged_mode()?;
            s.flow.begin(Busy::Rayfish(mode)).then_some((s.id, mode))
        })?;
        let Some((id, mode)) = started else {
            // Not a Rayfish step, a step runs, or "Check again" is due.
            return self.view_of(entry);
        };
        let core = self.clone();
        detached(async move {
            let host = core.inner.clone();
            let result = tokio::task::spawn_blocking(move || host.host.privileged(mode))
                .await
                .unwrap_or_else(|_| Err(InstallError::Spawn("the setup step stopped".into())));
            core.same(entry, id, |f| f.privileged_done(mode, &result));
            if !matches!(result, Err(InstallError::Timeout { .. })) {
                core.detect(entry, id).await;
            }
            core.same(entry, id, Flow::end);
            core.run_tasks(entry, id).await;
        })
        .await;
        self.view_of(entry)
    }

    pub async fn create(&self, label: &str, name: String) -> Reply {
        let entry = entry_of(label)?;
        if let Err(e) = flow::check_text_arg("network name", &name, MAX_NAME_INPUT) {
            self.current(entry, |s| s.flow.fail(&e))?;
            return self.view_of(entry);
        }
        let Some(id) = self.begin(entry, Busy::Creating)? else {
            return self.view_of(entry);
        };
        let core = self.clone();
        detached(async move {
            let result = flow::create(&core.inner.admin, &name).await;
            core.network_done(entry, id, result).await;
        })
        .await;
        self.view_of(entry)
    }

    /// `code` is the raw paste: capped here, then decoded by `flow::join`
    /// (whitespace removed; any other odd character fails the decode).
    pub async fn join(&self, label: &str, code: String) -> Reply {
        let entry = entry_of(label)?;
        if code.len() > MAX_CODE_INPUT {
            drop(code);
            self.current(entry, |s| {
                s.flow.fail(
                    "invalid invite code: too long (an invite code has at most 120 characters)",
                )
            })?;
            return self.view_of(entry);
        }
        let Some(id) = self.begin(entry, Busy::Joining)? else {
            return self.view_of(entry);
        };
        let core = self.clone();
        detached(async move {
            let result = flow::join(&core.inner.admin, &code).await;
            drop(code);
            core.network_done(entry, id, result).await;
        })
        .await;
        self.view_of(entry)
    }

    pub async fn engine(&self, label: &str) -> Reply {
        let entry = entry_of(label)?;
        let retry = self.current(entry, |s| s.flow.retry_engine().then_some(s.id))?;
        if let Some(id) = retry {
            self.run_tasks(entry, id).await;
        }
        self.view_of(entry)
    }

    pub async fn open_rayfish(&self, label: &str) -> Reply {
        let entry = entry_of(label)?;
        let Some(id) = self.begin(entry, Busy::OpeningApp)? else {
            return self.view_of(entry);
        };
        let host = self.inner.clone();
        let result = tokio::task::spawn_blocking(move || host.host.open_rayfish_app())
            .await
            .unwrap_or_else(|_| Err("Rayfish could not be opened.".into()));
        self.same(entry, id, |f| {
            if let Err(e) = &result {
                f.fail(e);
            }
            f.end();
        });
        self.view_of(entry)
    }

    async fn network_done(
        &self,
        entry: Entry,
        id: u64,
        result: Result<flow::NetworkDone, flow::StepError>,
    ) {
        self.same(entry, id, |f| {
            f.network_done(result);
            f.end();
        });
        self.run_tasks(entry, id).await;
        #[cfg(test)]
        self.inner.finished.fetch_add(1, Ordering::SeqCst);
    }

    /// Detect Rayfish for flow `id` (its refusal included). The caller holds
    /// the flow's busy state.
    async fn detect(&self, entry: Entry, id: u64) {
        let reading = flow::read(self.inner.admin.client()).await;
        let Some(refusal) = self.same(entry, id, |f| f.refusal()) else {
            return;
        };
        let host = self.inner.clone();
        let probe = reading.probe;
        let facts = tokio::task::spawn_blocking(move || host.host.facts(probe, refusal)).await;
        match facts {
            Ok(facts) => {
                let state = setup::detect(&facts);
                self.same(entry, id, |f| f.detected(state, reading.on_network));
            }
            Err(_) => {
                self.same(entry, id, |f| f.fail("Rayfish could not be checked."));
            }
        }
    }

    /// Run the steps the flow asks for without a click (the engine agent).
    async fn run_tasks(&self, entry: Entry, id: u64) {
        loop {
            let next = self.same(entry, id, |f| {
                f.next_task() == Some(Task::InstallEngine) && f.begin(Busy::Engine)
            });
            if next != Some(true) {
                return;
            }
            let host = self.inner.clone();
            let result = tokio::task::spawn_blocking(move || host.host.install_engine())
                .await
                .unwrap_or_else(|_| Err("the engine step stopped".into()));
            self.same(entry, id, |f| {
                f.engine_done(result);
                f.end();
            });
        }
    }
}

/// Run `fut` in its own task and wait for it: if the caller is dropped (the
/// window closed), the task still runs to the end.
async fn detached(fut: impl Future<Output = ()> + Send + 'static) {
    let _ = tokio::spawn(fut).await;
}

#[cfg(test)]
mod tests;
