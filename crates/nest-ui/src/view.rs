//! Tray menu model (S-M5): [`MenuModel`] (rows, labels, enabled, checked,
//! action ids) built from a [`MenuInput`]: the engine's view (or the app's own
//! Rayfish read when the engine is down), a [`Setup`] summary and a few app
//! flags. Every decision about what the menu shows lives here; nest-app only
//! renders the rows (`tray.rs`) and runs their [`Action`]s.
//!
//! Peer- and daemon-supplied text (hostnames, network names, versions,
//! messages) passes through `clean_name` / `clean_message` before it reaches
//! a label, so a label is one safe line of bounded length; [`menu_text`] then
//! escapes `&` for the native menu. Text handed to the clipboard
//! ([`Action::Copy`]) is exactly a mesh name that passed Rayfish's own label
//! rule, or an IPv6 address: never a label.
//!
//! The top row is the switch ([`SwitchRow`]: title, state line, on/off,
//! enabled), drawn natively by nest-app over a check row with the same facts.
//! Device rows say `Connected` / `Not connected` from Rayfish's state; an
//! idle device (Rayfish `Idle`: no live link, nothing checked) says
//! `Checking…`, then what the menu's own ping found ([`IdleChecks`]), and
//! `Not checked` when no answer counts. A `.ray` name is shown only when
//! the name Rayfish reports for the machine on that network is a valid DNS
//! label and no other machine on that network reports the same name: the
//! rule Rayfish's Magic DNS table is built by (`DnsNames`). Nothing here
//! sends a DNS query.
//!
//! `Setup` is the menu's summary of the Rayfish install state. There is one
//! detection, S-M3's [`crate::setup::detect`]: [`Setup::detect`] feeds it the
//! local facts and what the engine's (or the app's own) `Status` read said,
//! and maps the [`SetupState`] onto `Setup` ([`Setup::of`]).
//!
//! [`Platform`] names this computer ("This Mac" / "This PC") and decides how
//! a Rayfish problem is offered: macOS opens the app's Setup window; Windows
//! (X-WA1) has no setup steps in the app yet (X-WA2) and names the
//! installer's `-WithRayfish` instead.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use nest_core::engine::EngineView;
use nest_core::ray::model::{
    Conn, Machine, Online, Overview, PingReport, clean_message, clean_name,
};
use nest_core::ray::mutate::check_ray_label;
use nest_core::ray::transfer::FileQueues;

use crate::setup::{Arch, RayProbe, Refusal, ServiceFacts, SetupFacts, SetupState, SocketFact};

/// Approvals window logic (S-M8).
pub mod approvals;
/// Invite logic of the main window's Add a device page (S-M7, M-R4).
pub mod invite;
/// Main window logic (M-R2): device list, details, ping.
pub mod main_window;
/// Dock and Cmd-Tab presence, start kind and app menu texts (M-R3).
pub mod presence;

/// The Rayfish version this Nestwork is built against: one pin, in
/// [`crate::install::RAYFISH_VERSION`] (next to the binary hashes).
pub const SUPPORTED_RAYFISH: &str = crate::install::RAYFISH_VERSION;

/// Devices listed per network at most (a machine is listed under its first
/// network); past it, one line says how many more there are.
pub const MAX_GROUP_DEVICES: usize = 100;

/// Device rows per network at the top level; a network with more also gets
/// an "All devices (N)" submenu: exactly the devices listed under that
/// network (all of them, up to [`MAX_GROUP_DEVICES`]), N their count.
pub const TOP_DEVICE_ROWS: usize = 3;

/// The menu pings an idle device at most once in this time (when it opens).
pub const IDLE_CHECK_EVERY: Duration = Duration::from_secs(60);

/// A ping's answer (or its lack) counts this long; after that the device is
/// "Not checked" until the menu checks it again.
pub const IDLE_CHECK_VALID_FOR: Duration = Duration::from_secs(60);

/// Time limit of one idle check (one Rayfish `Ping` probe, dial included).
/// No answer within it counts as "Not connected".
pub const IDLE_CHECK_TIMEOUT: Duration = Duration::from_secs(8);

/// Probes in one idle check (one Rayfish `Ping` request).
pub const IDLE_CHECK_PROBES: u32 = 1;

/// Idle checks running at the same time at most (one Rayfish connection
/// each); the others wait in line and start as running ones end.
pub const MAX_RUNNING_CHECKS: usize = 4;

/// A started check that never reports (its task was lost) stops counting
/// as running, and frees its slot, this long after [`IDLE_CHECK_TIMEOUT`]:
/// the ping itself always ends within the timeout, so a check still open
/// past it plus this margin will not report.
pub const IDLE_CHECK_GRACE: Duration = Duration::from_secs(2);

/// The title of the switch row.
pub const SWITCH_TITLE: &str = "Nestwork";

/// What VoiceOver says for the switch.
pub const SWITCH_ACCESSIBILITY_LABEL: &str = "Nestwork connection";

/// "Waiting to join …" rows shown at most.
pub const MAX_PENDING_JOIN_ROWS: usize = 5;

/// Longest error text shown in the toggle's error row (characters).
pub const MAX_ERROR_CHARS: usize = 120;

/// After Rayfish accepted `Up`/`Down`, the toggle shows the wanted state
/// ("Connecting…" / "Disconnecting…") until a reading agrees, at most this
/// long; then the reading wins as it is. The engine polls Rayfish every 5 s.
pub const PENDING_TOGGLE_FOR: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// Shown on Windows where macOS offers a Rayfish setup step: the installer
/// (`install.ps1 -WithRayfish`) installs, updates or starts Rayfish and makes
/// this account its operator (docs/install.md section 9).
pub const WINDOWS_RAYFISH_HINT: &str =
    "To install, update or start Rayfish, run the Nestwork installer again with -WithRayfish";

/// Windows: Rayfish reports app mode (rf:src/daemon/mesh/bootstrap.rs:1576-1586:
/// only the app that manages it may connect or disconnect). Windows has no
/// Rayfish app, so no "Open Rayfish" row either.
pub const WINDOWS_APP_MODE: &str =
    "Rayfish is in app mode: it takes no connect or disconnect from Nestwork";

/// Shown when no WebView2 runtime was found on Windows; the rows that open a
/// window are disabled. The app looks for the runtime once, when it starts:
/// one installed later counts after the app is started again.
pub const WEBVIEW_MISSING: &str = "WebView2 runtime needed to open Nestwork's windows";

/// The OS the menu is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
}

impl Platform {
    /// This build's OS. Linux builds the menu like macOS until its app slice
    /// (X-LA1) decides otherwise; no Linux app runs it today.
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Mac
        }
    }

    /// "This Mac" / "This PC".
    pub fn this_device(self) -> &'static str {
        match self {
            Platform::Mac => "This Mac",
            Platform::Windows => "This PC",
        }
    }

    /// "this Mac" / "this PC", inside a sentence.
    pub fn this_device_lower(self) -> &'static str {
        match self {
            Platform::Mac => "this Mac",
            Platform::Windows => "this PC",
        }
    }

    /// The Nestwork main window ("Open Nestwork…", M-R2) is offered: on
    /// macOS and, since X-WA4, on Windows (its texts name this computer,
    /// [`main_window::MainView::build`] takes the platform). "Add a device…"
    /// and "Join a network…" open it on its Add page (M-R4).
    pub fn has_main_window(self) -> bool {
        match self {
            Platform::Mac | Platform::Windows => true,
        }
    }
}

/// Which side of [`SUPPORTED_RAYFISH`] a running daemon is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionSide {
    Older,
    Newer,
}

/// What the menu needs to know about Rayfish on this Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    /// Standalone daemon of the supported version, data plane up.
    Ready,
    /// No Rayfish service on this Mac.
    NotInstalled,
    /// Installed, but its socket does not answer.
    NotRunning,
    /// Installed and not running, and its program is not root-owned or can be
    /// changed by others: never started, reinstall offered.
    UnsafeService,
    /// The daemon answers but runs another version (cleaned text).
    OtherVersion { side: VersionSide, version: String },
    /// Rayfish.app runs the network; only it may connect or disconnect
    /// (rf:src/daemon/mesh/bootstrap.rs:1576-1586).
    AppMode,
    /// The daemon answers with `active == false`: data plane down, control
    /// plane still up, so peers still see this Mac
    /// (rf:src/daemon/mesh/runtime.rs:2162-2172).
    Standby,
    /// Something setup cannot fix (untrusted socket, unsupported processor):
    /// one line, no action.
    Problem(String),
}

/// Facts the app reads from the file system (no daemon): S-M3's probes
/// without the `Status` part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFacts {
    /// `/Applications/Rayfish.app` exists.
    pub app_installed: bool,
    /// The standalone service's LaunchDaemon and its program
    /// (`setup::service_facts`).
    pub service: Option<ServiceFacts>,
    /// The daemon socket (`setup::socket_fact`).
    pub socket: SocketFact,
}

impl Default for LocalFacts {
    fn default() -> Self {
        LocalFacts {
            app_installed: false,
            service: None,
            socket: SocketFact::Missing,
        }
    }
}

impl Setup {
    /// The menu's detection: S-M3's [`crate::setup::detect`] over `local`
    /// and a probe made from `overview` (the engine's or the app's own
    /// `Status` read; none = not running). `app_refused`: Rayfish refused
    /// `Up`/`Down` as managed by Rayfish.app.
    pub fn detect(overview: Option<&Overview>, local: &LocalFacts, app_refused: bool) -> Setup {
        let probe = match overview {
            Some(o) => RayProbe::Running {
                version: o.daemon_version.clone(),
                active: o.active,
                // Not in the overview; the Setup window warns about it.
                auto_update: false,
            },
            None => RayProbe::NotRunning,
        };
        let facts = SetupFacts {
            app_installed: local.app_installed,
            service: local.service.clone(),
            socket: local.socket.clone(),
            probe,
            refusal: app_refused.then_some(Refusal::ManagedByApp),
            arch: Arch::current(),
        };
        Setup::of(&crate::setup::detect(&facts))
    }

    /// The menu's view of a [`SetupState`].
    pub fn of(state: &SetupState) -> Setup {
        let version = |v: &str| {
            if v.is_empty() {
                "(no version)".to_owned()
            } else {
                clean_name(v)
            }
        };
        match state {
            SetupState::NotInstalled => Setup::NotInstalled,
            SetupState::Ready { active: true, .. } => Setup::Ready,
            SetupState::Ready { active: false, .. } => Setup::Standby,
            SetupState::Outdated { version: v, .. } => Setup::OtherVersion {
                side: VersionSide::Older,
                version: version(v),
            },
            // A version we cannot read is treated as newer: never offer a
            // downgrade.
            SetupState::TooNew { version: v, .. }
            | SetupState::UnknownVersion { version: v, .. } => Setup::OtherVersion {
                side: VersionSide::Newer,
                version: version(v),
            },
            SetupState::Stopped { safe: true } => Setup::NotRunning,
            SetupState::Stopped { safe: false } => Setup::UnsafeService,
            SetupState::AppMode { .. } => Setup::AppMode,
            SetupState::UntrustedSocket => Setup::Problem(
                "The Rayfish socket is not owned by root; Nestwork sends it no changes".into(),
            ),
            SetupState::Unreachable(why) => {
                Setup::Problem(format!("Rayfish does not answer: {}", clean_message(why)))
            }
            SetupState::Unsupported => {
                Setup::Problem("This Mac's processor is not supported by Rayfish".into())
            }
        }
    }
}

/// What the app knows about the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineState {
    /// No answer yet (the app just started).
    Unknown,
    /// The engine answered with this view.
    Reachable(EngineView),
    /// The engine did not answer; `fallback` is the app's own Rayfish
    /// `Status` read, or why it failed (cleaned).
    Unreachable { fallback: Result<Overview, String> },
}

impl EngineState {
    /// The Rayfish overview to show, from whichever source has one.
    pub fn overview(&self) -> Option<&Overview> {
        match self {
            EngineState::Reachable(v) => v.overview.as_ref(),
            EngineState::Unreachable { fallback } => fallback.as_ref().ok(),
            EngineState::Unknown => None,
        }
    }

    /// F-1: what the file lists are while Rayfish's file lists are not
    /// read, or None when they should be. The app reads them only while it
    /// has a reading of Rayfish's status (from the engine or its own), so
    /// nothing polls Rayfish while it is missing or not running or setup is
    /// not done.
    pub fn files_not_read(&self) -> Option<FilesReading> {
        match self {
            EngineState::Unknown => Some(FilesReading::NotRead),
            _ if self.overview().is_none() => Some(FilesReading::Failed(FILES_NO_STATUS.into())),
            _ => None,
        }
    }
}

/// The file lists' reason while no Rayfish status reading exists.
pub const FILES_NO_STATUS: &str =
    "Nestwork has no reading of Rayfish's status now, so it does not read Rayfish's file lists";

/// Everything [`MenuModel::build`] looks at.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuInput {
    /// The OS the menu is for ([`Platform::current`] in the app).
    pub platform: Platform,
    /// No WebView2 runtime was found (Windows): windows cannot open, so
    /// their rows are disabled and [`WEBVIEW_MISSING`] says why.
    pub webview_missing: bool,
    pub engine: EngineState,
    pub setup: Setup,
    /// An `Up`/`Down` is in flight (the toggle is disabled meanwhile).
    pub toggle_busy: bool,
    /// The last `Up`/`Down` failed with this (already cleaned) message.
    pub toggle_error: Option<String>,
    /// Rayfish accepted `Up` (true) / `Down` (false) and no reading shows it
    /// yet ([`PendingToggle::settle`] decides how long).
    pub pending_connected: Option<bool>,
    /// "Open at login" state; `None` = unknown (not read yet, or the
    /// LaunchAgents folder could not be read): the row is disabled.
    pub open_at_login: Option<bool>,
    /// An "Open at login" change is in flight (row disabled meanwhile).
    pub login_busy: bool,
    /// The last "Open at login" change failed with this (cleaned) message.
    pub login_error: Option<String>,
    /// "Restart engine" is in flight (row disabled meanwhile).
    pub engine_busy: bool,
    /// The last "Restart engine" failed with this (cleaned) message.
    pub engine_error: Option<String>,
    /// This app's version (`CARGO_PKG_VERSION`).
    pub app_version: String,
    /// The menu's own pings of idle devices, by full endpoint id, as they
    /// stand now ([`IdleChecks::view`]). A device not in the map has no
    /// running check and no answer that still counts.
    pub idle_checks: HashMap<String, IdleCheck>,
    /// The app's last read of Rayfish's file lists (`ListFiles`, F-1).
    pub files: FilesReading,
}

/// What the app last read of Rayfish's file lists (F-1).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum FilesReading {
    /// Not read yet.
    #[default]
    NotRead,
    Read(FileQueues),
    /// The last read failed with this (cleaned) message.
    Failed(String),
}

impl FilesReading {
    /// The lists, when the last read worked.
    pub fn queues(&self) -> Option<&FileQueues> {
        match self {
            FilesReading::Read(q) => Some(q),
            _ => None,
        }
    }

    /// Files Rayfish lists as waiting for this computer (0 unless read);
    /// F-3: what the window and the menu count is
    /// [`main_window::files::waiting_count`] (without queued offers).
    pub fn waiting(&self) -> usize {
        self.queues().map_or(0, |q| q.waiting.len())
    }
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/// What a click on a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `Up` (true) or `Down` (false).
    SetConnected(bool),
    /// Put exactly this text on the clipboard.
    Copy(String),
    /// Open a window or run a setup step (S-M6/7/8; a stub until then).
    Open(OpenKind),
    /// Turn "Open at login" on (true) or off.
    SetOpenAtLogin(bool),
    /// Quit the menu (the engine keeps running, plan §10 Q8).
    Quit,
}

/// Targets of [`Action::Open`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenKind {
    /// The main window, on its device list.
    Main,
    Approvals,
    /// The main window, on its "Add a device" page.
    AddDevice,
    /// The main window, on its Files page (F-1).
    Files,
    JoinNetwork,
    SetupRayfish,
    StartRayfish,
    UpdateRayfish,
    OpenRayfishApp,
    RestartEngine,
}

/// The native item type of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Item,
    /// A check item, with its checked state.
    Check(bool),
    /// An item that opens [`Row::children`].
    Submenu,
    Separator,
}

impl RowKind {
    fn same_type(self, other: RowKind) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

/// A colored dot in front of a device row (a menu item image).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dot {
    /// Connected: green, filled.
    Green,
    /// Not connected: grey, filled.
    Grey,
    /// Checking… / Not checked: grey ring.
    Ring,
}

/// One menu row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Unique within the menu, stable for a row's position and role (the
    /// native item id; events come back with it).
    pub id: String,
    pub kind: RowKind,
    /// Display text, already safe (one line, bounded). Pass it through
    /// [`menu_text`] before handing it to the native menu.
    pub label: String,
    pub enabled: bool,
    pub action: Option<Action>,
    pub children: Vec<Row>,
    /// Image in front of the label (device rows only).
    pub icon: Option<Dot>,
}

impl Row {
    fn item(id: impl Into<String>, label: impl Into<String>, action: Option<Action>) -> Row {
        Row {
            id: id.into(),
            kind: RowKind::Item,
            label: label.into(),
            enabled: action.is_some(),
            action,
            children: Vec::new(),
            icon: None,
        }
    }

    /// A disabled line of text.
    fn info(id: impl Into<String>, label: impl Into<String>) -> Row {
        Row::item(id, label, None)
    }

    fn submenu(id: impl Into<String>, label: impl Into<String>, children: Vec<Row>) -> Row {
        Row {
            id: id.into(),
            kind: RowKind::Submenu,
            label: label.into(),
            enabled: !children.is_empty(),
            action: None,
            children,
            icon: None,
        }
    }

    fn separator(id: String) -> Row {
        Row {
            id,
            kind: RowKind::Separator,
            label: String::new(),
            enabled: false,
            action: None,
            children: Vec::new(),
            icon: None,
        }
    }
}

/// What the native switch row at the top of the menu shows (nest-app draws
/// it over the [`SWITCH_ROW_ID`] row, a check row with the same meaning
/// that stays as the fallback and for the in-place update).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchRow {
    /// [`SWITCH_TITLE`].
    pub title: String,
    /// The line under the title: "Connected", "Disconnected",
    /// "Connecting…", "Disconnecting…", "Starting…" or "Status unknown".
    pub line: String,
    /// The switch is on.
    pub on: bool,
    /// The switch can be clicked (exactly when the fallback row is enabled).
    pub enabled: bool,
    /// The switch's accessibility label ([`SWITCH_ACCESSIBILITY_LABEL`]).
    pub accessibility_label: String,
}

impl SwitchRow {
    /// The label of the fallback check row, and so the title of the menu
    /// item the view is drawn over: `<title> — <line>`.
    pub fn item_title(&self) -> String {
        format!("{} — {}", self.title, self.line)
    }
}

/// Id of the switch row (the Connected toggle).
pub const SWITCH_ROW_ID: &str = "connected";

/// The whole tray menu plus the icon's tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub rows: Vec<Row>,
    pub tooltip: String,
    /// The switch row's view; the same facts as the [`SWITCH_ROW_ID`] row.
    pub switch: SwitchRow,
}

impl MenuModel {
    /// Build the menu for `input`. Pure.
    pub fn build(input: &MenuInput) -> MenuModel {
        let overview = input.engine.overview();
        let mut sections: Vec<Vec<Row>> = Vec::new();

        let (status, switch) = status_section(input, overview);
        sections.push(status);
        if let Some(o) = overview {
            let names = DnsNames::of(o);
            sections.push(vec![this_mac_row(o, &names, input.platform)]);
            sections.push(device_section(o, input, &names));
        }
        let mut actions = action_section(input, overview);
        if input.webview_missing {
            disable_window_rows(&mut sections);
            disable_window_rows(std::slice::from_mut(&mut actions));
            actions.push(Row::info("webview", WEBVIEW_MISSING));
        }
        sections.push(actions);
        let mut footer = footer_section(input, overview);
        if input.webview_missing {
            // "Open Nestwork…" opens a window too.
            disable_window_rows(std::slice::from_mut(&mut footer));
        }
        sections.push(footer);

        let mut rows = Vec::new();
        for section in sections.into_iter().filter(|s| !s.is_empty()) {
            if !rows.is_empty() {
                rows.push(Row::separator(format!("sep/{}", rows.len())));
            }
            rows.extend(section);
        }
        MenuModel {
            rows,
            tooltip: tooltip(input),
            switch,
        }
    }

    /// True when `other` has the same rows (ids, item types, submenus) so
    /// the native menu can be updated in place (`set_text` / `set_enabled` /
    /// `set_checked`) instead of rebuilt (plan R6: rebuilding an open menu
    /// may close it).
    pub fn same_shape(&self, other: &MenuModel) -> bool {
        fn same(a: &[Row], b: &[Row]) -> bool {
            a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| {
                    x.id == y.id && x.kind.same_type(y.kind) && same(&x.children, &y.children)
                })
        }
        same(&self.rows, &other.rows)
    }

    /// The row with `id`, at any depth.
    pub fn find(&self, id: &str) -> Option<&Row> {
        fn walk<'a>(rows: &'a [Row], id: &str) -> Option<&'a Row> {
            rows.iter().find_map(|r| {
                if r.id == id {
                    Some(r)
                } else {
                    walk(&r.children, id)
                }
            })
        }
        walk(&self.rows, id)
    }

    /// The action of the enabled row `id` (what a click on it does).
    pub fn action(&self, id: &str) -> Option<&Action> {
        self.find(id)
            .filter(|r| r.enabled)
            .and_then(|r| r.action.as_ref())
    }

    /// Plain-text rendering for golden tests and logs: one line per row,
    /// `[x]`/`[ ]` for check items, `(green)`/`(grey)`/`(ring)` for dots,
    /// `>` for submenus (children indented), `(disabled)` and `=> action` at
    /// the end; then the tooltip and the switch row's view.
    pub fn render_text(&self) -> String {
        fn walk(out: &mut String, rows: &[Row], depth: usize) {
            for r in rows {
                let indent = "    ".repeat(depth);
                if r.kind == RowKind::Separator {
                    let _ = writeln!(out, "{indent}----");
                    continue;
                }
                let mark = match r.kind {
                    RowKind::Check(true) => "[x] ",
                    RowKind::Check(false) => "[ ] ",
                    _ => "",
                };
                let dot = match r.icon {
                    Some(Dot::Green) => "(green) ",
                    Some(Dot::Grey) => "(grey) ",
                    Some(Dot::Ring) => "(ring) ",
                    None => "",
                };
                let _ = write!(out, "{indent}{mark}{dot}{}", r.label);
                if r.kind == RowKind::Submenu {
                    out.push_str(" >");
                }
                if !r.enabled {
                    out.push_str("  (disabled)");
                }
                if let Some(a) = &r.action {
                    let _ = write!(out, "  => {}", describe(a));
                }
                out.push('\n');
                walk(out, &r.children, depth + 1);
            }
        }
        let mut out = String::new();
        walk(&mut out, &self.rows, 0);
        let _ = writeln!(out, "tooltip: {}", self.tooltip);
        let s = &self.switch;
        let _ = writeln!(
            out,
            "switch: {} / {} [{}]{}",
            s.title,
            s.line,
            if s.on { "on" } else { "off" },
            if s.enabled { "" } else { " (disabled)" }
        );
        out
    }
}

fn describe(a: &Action) -> String {
    match a {
        Action::SetConnected(true) => "up".into(),
        Action::SetConnected(false) => "down".into(),
        Action::Copy(text) => format!("copy {text:?}"),
        Action::Open(kind) => format!("open {kind:?}"),
        Action::SetOpenAtLogin(on) => format!("open at login {on}"),
        Action::Quit => "quit".into(),
    }
}

/// `label` for the native menu. muda (Tauri's menu crate, 0.20.0) strips
/// mnemonic markers from every title on macOS: a lone `&` is dropped and
/// `&&` becomes `&` (muda-0.20.0/src/platform_impl/macos/util.rs:17-33,
/// applied in mod.rs:269 `set_text` and ns_menu_item.rs:61 on create). So
/// every `&` is doubled; the user then sees the label unchanged.
pub fn menu_text(label: &str) -> String {
    label.replace('&', "&&")
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// The toggle can send `Up`/`Down` at all (S-M5 brief: disabled when
/// Rayfish is down, in app mode, or not installed).
fn toggle_allowed(input: &MenuInput, overview: Option<&Overview>) -> bool {
    overview.is_some()
        && !matches!(
            input.setup,
            Setup::AppMode | Setup::NotInstalled | Setup::NotRunning | Setup::UnsafeService
        )
}

/// The switch row: Rayfish's data plane is up (`Status.active`), or the
/// change Rayfish accepted and no reading shows yet.
fn switch_row(input: &MenuInput, overview: Option<&Overview>) -> SwitchRow {
    let (line, on, enabled) = match (input.pending_connected, overview) {
        // Accepted, not visible in a reading yet: show where it is going.
        (Some(true), _) => ("Connecting…", true, false),
        (Some(false), _) => ("Disconnecting…", false, false),
        (None, Some(o)) => (
            if o.active {
                "Connected"
            } else {
                "Disconnected"
            },
            o.active,
            toggle_allowed(input, overview) && !input.toggle_busy,
        ),
        // No reading yet.
        (None, None) if input.engine == EngineState::Unknown => ("Starting…", false, false),
        // No daemon on this Mac or it does not run: no mesh traffic.
        (None, None)
            if matches!(
                input.setup,
                Setup::NotInstalled | Setup::NotRunning | Setup::UnsafeService
            ) =>
        {
            ("Disconnected", false, false)
        }
        // Rayfish may run, but nothing could read it.
        (None, None) => ("Status unknown", false, false),
    };
    SwitchRow {
        title: SWITCH_TITLE.into(),
        line: line.into(),
        on,
        enabled,
        accessibility_label: SWITCH_ACCESSIBILITY_LABEL.into(),
    }
}

/// The line under the switch after a failed click, in the menu and the
/// main window alike.
fn toggle_error_line(input: &MenuInput) -> Option<String> {
    input
        .toggle_error
        .as_ref()
        .map(|e| format!("Could not change: {}", clean_capped(e, MAX_ERROR_CHARS)))
}

fn status_section(input: &MenuInput, overview: Option<&Overview>) -> (Vec<Row>, SwitchRow) {
    let mut rows = Vec::new();
    let switch = switch_row(input, overview);
    rows.push(Row {
        id: SWITCH_ROW_ID.into(),
        kind: RowKind::Check(switch.on),
        label: switch.item_title(),
        enabled: switch.enabled,
        action: Some(Action::SetConnected(!switch.on)),
        children: Vec::new(),
        icon: None,
    });
    if let Some(line) = toggle_error_line(input) {
        rows.push(Row::info("toggle-error", line));
    }

    if input.engine == EngineState::Unknown {
        return (rows, switch);
    }

    let (line, fix) = setup_step(&input.setup, input.platform);
    if !line.is_empty() {
        rows.push(Row::info("state", line));
    }
    rows.extend(fix);

    if let EngineState::Unreachable { .. } = input.engine {
        rows.push(Row::info("engine", engine_down(input.platform)));
        let mut restart = Row::item(
            "engine-action",
            if input.engine_busy {
                "Restarting engine…"
            } else {
                "Restart engine"
            },
            Some(Action::Open(OpenKind::RestartEngine)),
        );
        restart.enabled = !input.engine_busy;
        rows.push(restart);
    }
    if let Some(e) = &input.engine_error {
        rows.push(Row::info(
            "engine-error",
            format!(
                "Could not restart the engine: {}",
                clean_capped(e, MAX_ERROR_CHARS)
            ),
        ));
    }

    (rows, switch)
}

/// What the menu says when the engine does not answer. Windows: the app
/// only knows that the control pipe gave no answer (no engine, or one that
/// hangs); macOS asks launchd first.
fn engine_down(platform: Platform) -> &'static str {
    match platform {
        Platform::Mac => "Nestwork engine is not running",
        Platform::Windows => "Nestwork engine does not answer",
    }
}

/// The line about Rayfish's install state (empty when ready) and the menu
/// row that fixes it, if any: a step that opens something on macOS; on
/// Windows, the installer's hint.
fn setup_step(setup: &Setup, platform: Platform) -> (String, Option<Row>) {
    let (mut line, step): (String, Option<(&str, OpenKind)>) = match setup {
        Setup::Ready => (String::new(), None),
        Setup::NotInstalled => (
            "Rayfish is not installed".into(),
            Some(("Set up Rayfish…", OpenKind::SetupRayfish)),
        ),
        Setup::NotRunning => (
            "Rayfish is not running".into(),
            Some(("Start Rayfish…", OpenKind::StartRayfish)),
        ),
        Setup::OtherVersion {
            side: VersionSide::Older,
            version,
        } => (
            format!(
                "Rayfish {} is older than this Nestwork supports ({SUPPORTED_RAYFISH})",
                clean_name(version)
            ),
            Some(("Update Rayfish…", OpenKind::UpdateRayfish)),
        ),
        Setup::OtherVersion {
            side: VersionSide::Newer,
            version,
        } => (
            format!(
                "Rayfish {} is newer than this Nestwork supports ({SUPPORTED_RAYFISH})",
                clean_name(version)
            ),
            None,
        ),
        Setup::UnsafeService => (
            "Rayfish's service is not owned by root; Nestwork will not start it".into(),
            Some(("Update Rayfish…", OpenKind::UpdateRayfish)),
        ),
        Setup::AppMode => (
            "The Rayfish app manages this connection".into(),
            Some(("Open Rayfish", OpenKind::OpenRayfishApp)),
        ),
        Setup::Problem(why) => (clean_capped(why, MAX_ERROR_CHARS), None),
        Setup::Standby => (
            format!(
                "Standby: mesh traffic off; peers still see {}",
                platform.this_device_lower()
            ),
            None,
        ),
    };
    if platform == Platform::Mac {
        let fix =
            step.map(|(label, kind)| Row::item("state-action", label, Some(Action::Open(kind))));
        return (line, fix);
    }
    // Windows: no setup window yet (X-WA2). The app has no service facts
    // there, so "not installed" only means that no daemon answered; a step
    // becomes the installer's hint, and Rayfish.app does not exist.
    if matches!(
        setup,
        Setup::NotInstalled | Setup::NotRunning | Setup::UnsafeService
    ) {
        // Every failed read lands here; the cause is not known.
        line = "Rayfish does not answer".into();
    }
    if *setup == Setup::AppMode {
        // Rayfish says an app manages it (it refuses Up/Down from us);
        // there is no Rayfish app on Windows to open.
        line = WINDOWS_APP_MODE.into();
    }
    let hint = step
        .filter(|&(_, kind)| kind != OpenKind::OpenRayfishApp)
        .map(|_| Row::info("state-hint", WINDOWS_RAYFISH_HINT));
    (line, hint)
}

/// Which `<host>.<network>.ray` names the menu shows. Nothing is resolved:
/// a name is shown when the name Rayfish reports for the machine on that
/// network (one `Status` reading) is a valid label and no other machine on
/// that network reports the same name, the rule Rayfish builds its Magic
/// DNS table by. Rayfish fills its table from each network's
/// roster: one name per member (Status reports the same roster name,
/// rf:src/daemon/mesh/diagnostics.rs:626, and this node's own entry,
/// :554-564 and :688), skips names that are not a valid label
/// (rf:src/dns/mod.rs:177-181, `is_valid_hostname` = 1-63 of `a-z0-9-`, not
/// starting or ending with `-`, rf:src/hostname.rs:116-125), and answers
/// `<host>.<network>.ray` from the network's table
/// (rf:src/dns/mod.rs:389-403, `.ray` = rf:src/lib.rs:10). The table holds
/// one address per name, so a name two machines share on one network is
/// never shown: it could answer for the other one.
struct DnsNames {
    /// (network, hostname) → how many machines (this one included) carry it.
    count: HashMap<(String, String), usize>,
}

impl DnsNames {
    fn of(o: &Overview) -> DnsNames {
        let mut count: HashMap<(String, String), usize> = HashMap::new();
        let mut add = |net: &str, host: Option<&str>| {
            if let Some(h) = host {
                *count.entry((net.to_owned(), h.to_owned())).or_default() += 1;
            }
        };
        for n in &o.networks {
            add(&n.name, n.my_hostname.as_deref());
        }
        for m in &o.machines {
            for n in &m.networks {
                add(&n.name, n.hostname.as_deref());
            }
        }
        DnsNames { count }
    }

    /// `<host>.<network>.ray` when `host` is a valid label that only one
    /// machine reports on `network`; else `None`.
    fn name(&self, host: Option<&str>, network: &str) -> Option<String> {
        let host = host?;
        let unique = self
            .count
            .get(&(network.to_owned(), host.to_owned()))
            .is_some_and(|c| *c == 1);
        if unique {
            mesh_name(host, network)
        } else {
            None
        }
    }
}

/// "This Mac" / "This PC" (row id `this-mac` on every OS).
fn this_mac_row(o: &Overview, names: &DnsNames, platform: Platform) -> Row {
    let Some(first) = o.networks.first() else {
        return Row::info("this-mac", "Not on a network yet");
    };
    let this = platform.this_device();
    let label = match names.name(first.my_hostname.as_deref(), &first.name) {
        Some(name) => format!("{this}: {name}"),
        None => format!(
            "{this}: {} — {}",
            o.my_hostname()
                .map_or_else(|| clean_name(&o.short_id), clean_name),
            first.my_ipv6
        ),
    };
    let targets: Vec<(&str, Option<String>, std::net::Ipv6Addr)> = o
        .networks
        .iter()
        .map(|n| {
            (
                n.name.as_str(),
                names.name(n.my_hostname.as_deref(), &n.name),
                n.my_ipv6,
            )
        })
        .collect();
    Row::submenu("this-mac", label, copy_rows("this-mac", &targets))
}

/// "Copy name" / "Copy IPv6 address" rows for each (network, `.ray` name
/// from [`DnsNames`], address); with more than one network each label
/// names it.
fn copy_rows(prefix: &str, targets: &[(&str, Option<String>, std::net::Ipv6Addr)]) -> Vec<Row> {
    let many = targets.len() > 1;
    let mut rows = Vec::new();
    for (i, (net, name, ip)) in targets.iter().enumerate() {
        let on = if many {
            format!(" on {}", clean_name(net))
        } else {
            String::new()
        };
        if let Some(name) = name.clone() {
            rows.push(Row::item(
                format!("{prefix}/name/{i}"),
                format!("Copy name{on}"),
                Some(Action::Copy(name)),
            ));
        }
        rows.push(Row::item(
            format!("{prefix}/ip/{i}"),
            format!("Copy IPv6 address{on}"),
            Some(Action::Copy(copy_ipv6(*ip))),
        ));
    }
    rows
}

/// `<host>.<network>.ray`, the form of Rayfish's Magic DNS names
/// (rf:src/cli/gui.html:1097 builds it the same way; the resolver serves the
/// `.ray` zone, rf:src/dns/mod.rs:257-270). `None` unless both parts pass
/// Rayfish's own label rule ([`check_ray_label`]: 1-63 of `a-z0-9-`), so
/// copied text never carries peer-supplied odd characters.
pub fn mesh_name(host: &str, network: &str) -> Option<String> {
    (check_ray_label("hostname", host).is_ok() && check_ray_label("network name", network).is_ok())
        .then(|| format!("{host}.{network}.ray"))
}

/// The plain text of a mesh address, as copied (no brackets, no zone).
pub fn copy_ipv6(ip: std::net::Ipv6Addr) -> String {
    ip.to_string()
}

fn device_section(o: &Overview, input: &MenuInput, names: &DnsNames) -> Vec<Row> {
    let mut rows = Vec::new();

    let pending = &o.pending_networks;
    for (i, net) in pending.iter().take(MAX_PENDING_JOIN_ROWS).enumerate() {
        rows.push(Row::info(
            format!("pending-join/{i}"),
            format!("Waiting to be admitted to {}…", clean_name(net)),
        ));
    }
    if pending.len() > MAX_PENDING_JOIN_ROWS {
        rows.push(Row::info(
            "pending-join/more",
            format!(
                "…and {} more networks",
                pending.len() - MAX_PENDING_JOIN_ROWS
            ),
        ));
    }

    if o.networks.is_empty() {
        return rows;
    }

    let seen = name_counts(o);
    let ctx = DeviceCtx {
        seen: &seen,
        names,
        checks: &input.idle_checks,
        open_main: input.platform.has_main_window(),
    };

    for group in device_groups(o) {
        let prefix = group.prefix();
        match group.network {
            Some(n) => {
                rows.push(Row::info(
                    prefix.clone(),
                    format!("Devices on {}", clean_name(&o.networks[n].name)),
                ));
                if group.listed.is_empty() {
                    rows.push(Row::info(format!("{prefix}/empty"), "No other devices"));
                }
            }
            // Machines whose first network is not in the list (not from
            // Rayfish, but the view crossed a socket): still shown, never
            // dropped silently.
            None => rows.push(Row::info("net/other", "Other devices")),
        }
        group_rows(&mut rows, &prefix, &group.listed, &ctx);
        if group.hidden > 0 {
            rows.push(Row::info(
                format!("{prefix}/more"),
                format!("{} more devices — run `nestwork peers`", group.hidden),
            ));
        }
    }

    // The engine sent only part of the list.
    if let EngineState::Reachable(v) = &input.engine
        && v.truncated
        && v.total_machines > o.machines.len()
    {
        rows.push(Row::info(
            "more",
            format!(
                "{} more devices — run `nestwork peers`",
                v.total_machines - o.machines.len()
            ),
        ));
    }
    rows
}

/// The devices listed under one header: a network's (the machines whose
/// first network it is: a machine on several networks is listed once, and
/// `Machine::networks` keeps daemon order), or "Other devices".
struct Group<'a> {
    /// Index in `Overview::networks`; `None` for "Other devices".
    network: Option<usize>,
    /// The first [`MAX_GROUP_DEVICES`] of the group, in the overview's
    /// order (by name).
    listed: Vec<&'a Machine>,
    /// Devices of the group past [`MAX_GROUP_DEVICES`].
    hidden: usize,
}

impl<'a> Group<'a> {
    fn of(network: Option<usize>, mut members: Vec<&'a Machine>) -> Self {
        let hidden = members.len().saturating_sub(MAX_GROUP_DEVICES);
        members.truncate(MAX_GROUP_DEVICES);
        Group {
            network,
            listed: members,
            hidden,
        }
    }

    /// Row id prefix of the group's rows.
    fn prefix(&self) -> String {
        match self.network {
            Some(n) => format!("net/{n}"),
            None => "other".into(),
        }
    }
}

/// The menu's device groups, in daemon order of the networks; none when
/// this Mac is on no network.
fn device_groups(o: &Overview) -> Vec<Group<'_>> {
    if o.networks.is_empty() {
        return Vec::new();
    }
    let mut placed = vec![false; o.machines.len()];
    let mut groups = Vec::new();
    for (n, net) in o.networks.iter().enumerate() {
        let mut members = Vec::new();
        for (i, m) in o.machines.iter().enumerate() {
            if !placed[i] && m.networks.first().is_some_and(|f| f.name == net.name) {
                placed[i] = true;
                members.push(m);
            }
        }
        groups.push(Group::of(Some(n), members));
    }
    let others: Vec<&Machine> = o
        .machines
        .iter()
        .zip(&placed)
        .filter(|(_, p)| !**p)
        .map(|(m, _)| m)
        .collect();
    if !others.is_empty() {
        groups.push(Group::of(None, others));
    }
    groups
}

/// The idle devices the menu lists (Rayfish `Idle`: no live link, not
/// checked by Rayfish), in menu order: what [`IdleChecks::due`] picks from
/// when the menu opens.
pub fn idle_devices(o: &Overview) -> Vec<&Machine> {
    device_groups(o)
        .into_iter()
        .flat_map(|g| g.listed)
        .filter(|m| m.state == Online::Unknown)
        .collect()
}

/// How many machines show each name (lowercase, as cut for display).
fn name_counts(o: &Overview) -> HashMap<String, usize> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for m in &o.machines {
        *seen.entry(m.display_name().to_lowercase()).or_default() += 1;
    }
    seen
}

/// A device's shown name: its display name, with the short id when another
/// machine shows the same name (case-insensitive, as cut for display).
fn device_name(m: &Machine, seen: &HashMap<String, usize>) -> String {
    let name = m.display_name();
    let dup = seen.get(&name.to_lowercase()).copied().unwrap_or(0) > 1;
    if dup {
        format!("{name} ({})", clean_name(&m.short_id))
    } else {
        name
    }
}

struct DeviceCtx<'a> {
    seen: &'a HashMap<String, usize>,
    names: &'a DnsNames,
    checks: &'a HashMap<String, IdleCheck>,
    /// "Open Nestwork…" ends each "All devices (N)" submenu.
    open_main: bool,
}

/// The rows of one group: the first [`TOP_DEVICE_ROWS`] of `listed`,
/// Connected first, then by name; then, when it has more, "All devices (N)"
/// with every one of them (N = `listed.len()`) and, last, "Open Nestwork…"
/// (where the main window exists: [`Platform::has_main_window`]).
fn group_rows(rows: &mut Vec<Row>, prefix: &str, listed: &[&Machine], ctx: &DeviceCtx<'_>) {
    let mut top: Vec<&Machine> = listed.to_vec();
    // Stable: the devices keep the overview's name order within each rank.
    top.sort_by_key(|m| device_state(m, ctx.checks) != DeviceState::Connected);
    for (k, m) in top.iter().take(TOP_DEVICE_ROWS).enumerate() {
        rows.push(device_row(&format!("{prefix}/dev/{k}"), m, ctx));
    }
    if listed.len() > TOP_DEVICE_ROWS {
        let all = format!("{prefix}/all");
        let mut children: Vec<Row> = listed
            .iter()
            .enumerate()
            .map(|(k, m)| device_row(&format!("{all}/{k}"), m, ctx))
            .collect();
        if ctx.open_main {
            children.push(Row::separator(format!("{all}/sep")));
            children.push(open_main_row(format!("{all}/open")));
        }
        rows.push(Row::submenu(
            all,
            format!("All devices ({})", listed.len()),
            children,
        ));
    }
}

/// What the menu says about a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    /// Rayfish has a live link (`Active`), or it answered the menu's ping.
    Connected,
    /// Rayfish says `Offline`, or it did not answer the menu's ping.
    NotConnected,
    /// Idle in Rayfish; the menu's ping is running.
    Checking,
    /// Idle in Rayfish; no ping is running and no answer counts any more.
    NotChecked,
}

impl DeviceState {
    pub fn label(self) -> &'static str {
        match self {
            DeviceState::Connected => "Connected",
            DeviceState::NotConnected => "Not connected",
            DeviceState::Checking => "Checking…",
            DeviceState::NotChecked => "Not checked",
        }
    }

    pub fn dot(self) -> Dot {
        match self {
            DeviceState::Connected => Dot::Green,
            DeviceState::NotConnected => Dot::Grey,
            DeviceState::Checking | DeviceState::NotChecked => Dot::Ring,
        }
    }
}

/// Rayfish's state first; an idle device takes the menu's own check.
pub fn device_state(m: &Machine, checks: &HashMap<String, IdleCheck>) -> DeviceState {
    match m.state {
        Online::Online => DeviceState::Connected,
        Online::Offline => DeviceState::NotConnected,
        Online::Unknown => match checks.get(&m.endpoint_id) {
            Some(IdleCheck::Answered) => DeviceState::Connected,
            Some(IdleCheck::NoAnswer) => DeviceState::NotConnected,
            Some(IdleCheck::Running) => DeviceState::Checking,
            None => DeviceState::NotChecked,
        },
    }
}

/// `<name> — <name>.<network>.ray — <state>` with a dot; the middle part
/// only when [`DnsNames`] shows it. Submenu: what Rayfish
/// says about the link, then the copy rows.
fn device_row(id: &str, m: &Machine, ctx: &DeviceCtx<'_>) -> Row {
    let name = device_name(m, ctx.seen);
    let state = device_state(m, ctx.checks);
    // The network the row is listed under: its first.
    let dns = m
        .networks
        .first()
        .and_then(|n| ctx.names.name(n.hostname.as_deref(), &n.name));
    let label = match dns {
        Some(dns) => format!("{name} — {dns} — {}", state.label()),
        None => format!("{name} — {}", state.label()),
    };
    let targets: Vec<(&str, Option<String>, std::net::Ipv6Addr)> = m
        .networks
        .iter()
        .map(|n| {
            (
                n.name.as_str(),
                ctx.names.name(n.hostname.as_deref(), &n.name),
                n.ipv6,
            )
        })
        .collect();
    let mut children = vec![Row::info(format!("{id}/link"), link_line(m, state))];
    children.extend(copy_rows(id, &targets));
    let mut row = Row::submenu(id, label, children);
    row.icon = Some(state.dot());
    row
}

/// The submenu's first line, from the device's `state` ([`device_state`]):
/// the link Rayfish reports, or what the menu's ping found. Rayfish's
/// `Idle` and `Offline` both mean no live link.
fn link_line(m: &Machine, state: DeviceState) -> String {
    let rayfish_link = m.state == Online::Online;
    match state {
        // Connected without a live link in Rayfish: the ping's answer.
        DeviceState::Connected if !rayfish_link => return "Answered a ping".into(),
        // Not connected while Rayfish says idle: the ping found nothing.
        DeviceState::NotConnected if m.state == Online::Unknown => {
            return "No answer to a ping".into();
        }
        DeviceState::Connected => {}
        DeviceState::NotConnected | DeviceState::Checking | DeviceState::NotChecked => {
            return "No live link".into();
        }
    }
    let kind = conn_label(m.conn);
    match m.rtt_ms.and_then(rtt_text) {
        Some(rtt) => format!("{kind}, {rtt} round trip"),
        None => kind.into(),
    }
}

/// What Rayfish's link type is called in the menu and the main window.
fn conn_label(conn: Option<Conn>) -> &'static str {
    match conn {
        Some(Conn::Direct) => "Direct link",
        Some(Conn::Relay) => "Relayed link",
        Some(Conn::Tor) => "Link over Tor",
        Some(Conn::Unknown) | None => "Link type unknown",
    }
}

/// `12 ms`, `<1 ms`; `None` for a value that is not a time (a daemon reply
/// is input: NaN, negative, absurd).
fn rtt_text(ms: f64) -> Option<String> {
    if !ms.is_finite() || !(0.0..=600_000.0).contains(&ms) {
        return None;
    }
    Some(if ms < 1.0 {
        "<1 ms".into()
    } else {
        format!("{} ms", ms.round() as u64)
    })
}

/// No webview: every row in `sections` that opens a window is disabled
/// ([`MenuModel::build`] adds [`WEBVIEW_MISSING`] to the action section).
fn disable_window_rows(sections: &mut [Vec<Row>]) {
    fn walk(rows: &mut [Row]) {
        for r in rows {
            if let Some(Action::Open(kind)) = r.action
                && kind != OpenKind::RestartEngine
                && kind != OpenKind::OpenRayfishApp
            {
                r.enabled = false;
            }
            walk(&mut r.children);
        }
    }
    for section in sections.iter_mut() {
        walk(section);
    }
}

fn action_section(input: &MenuInput, overview: Option<&Overview>) -> Vec<Row> {
    let mut rows = Vec::new();
    let Some(o) = overview else { return rows };

    let engines = match &input.engine {
        EngineState::Reachable(v) => v.pending_engines.len(),
        _ => 0,
    };
    let requests: usize = o
        .networks
        .iter()
        .filter(|n| n.is_coordinator())
        .map(|n| n.pending_requests)
        .sum();
    let waiting = engines.saturating_add(requests);
    if waiting > 0 {
        rows.push(Row::item(
            "approvals",
            format!("{waiting} waiting for approval…"),
            Some(Action::Open(OpenKind::Approvals)),
        ));
    }
    let files = main_window::files::waiting_count(&input.files, &input.engine);
    if files > 0 && input.platform.has_main_window() {
        rows.push(Row::item(
            "files",
            files_waiting_label(files),
            Some(Action::Open(OpenKind::Files)),
        ));
    }
    if let Some(label) = received_label(input) {
        rows.push(Row::item(
            "received",
            label,
            Some(Action::Open(OpenKind::Files)),
        ));
    }
    if o.networks.is_empty() {
        rows.push(Row::item(
            "add",
            "Join a network…",
            Some(Action::Open(OpenKind::JoinNetwork)),
        ));
    } else {
        rows.push(Row::item(
            "add",
            "Add a device…",
            Some(Action::Open(OpenKind::AddDevice)),
        ));
    }
    rows
}

/// "1 file waiting…" / "3 files waiting…": offers Rayfish lists as
/// waiting for this computer (F-1).
pub fn files_waiting_label(n: usize) -> String {
    if n == 1 {
        "1 file waiting…".to_owned()
    } else {
        format!("{n} files waiting…")
    }
}

/// Characters of a received file's name the menu shows at most.
pub const MAX_RECEIVED_NAME_CHARS: usize = 40;

/// "Received report.pdf": the newest file the engine saved into Downloads
/// in the last hour (F-2), on a platform with the main window.
fn received_label(input: &MenuInput) -> Option<String> {
    if !input.platform.has_main_window() {
        return None;
    }
    let EngineState::Reachable(v) = &input.engine else {
        return None;
    };
    let newest = v.receive.as_ref()?.recent.first().filter(|f| f.fresh)?;
    Some(format!(
        "Received {}",
        clean_capped(&newest.name, MAX_RECEIVED_NAME_CHARS)
    ))
}

fn footer_section(input: &MenuInput, overview: Option<&Overview>) -> Vec<Row> {
    let login = input.open_at_login;
    let mut version = format!("Nestwork {}", clean_name(&input.app_version));
    if let Some(o) = overview {
        let _ = write!(version, " · Rayfish {}", clean_name(&o.daemon_version));
    }
    let mut rows: Vec<Row> = input
        .platform
        .has_main_window()
        .then(|| open_main_row("open-main".into()))
        .into_iter()
        .collect();
    rows.extend([Row {
        id: "login".into(),
        kind: RowKind::Check(login == Some(true)),
        label: "Open at login".into(),
        enabled: login.is_some() && !input.login_busy,
        action: Some(Action::SetOpenAtLogin(login != Some(true))),
        children: Vec::new(),
        icon: None,
    }]);
    if let Some(e) = &input.login_error {
        rows.push(Row::info(
            "login-error",
            format!(
                "Could not change Open at login: {}",
                clean_capped(e, MAX_ERROR_CHARS)
            ),
        ));
    }
    rows.push(Row::info("version", version));
    rows.push(Row::item("quit", "Quit Nestwork", Some(Action::Quit)));
    rows
}

/// "Open Nestwork…": opens the main window on its device list.
fn open_main_row(id: String) -> Row {
    Row::item(id, OPEN_MAIN_LABEL, Some(Action::Open(OpenKind::Main)))
}

/// The label of the rows that open the main window.
pub const OPEN_MAIN_LABEL: &str = "Open Nestwork…";

fn tooltip(input: &MenuInput) -> String {
    let base = match (&input.engine, &input.setup) {
        (EngineState::Unknown, _) => return "Nestwork".into(),
        (_, Setup::Ready) => "connected".to_string(),
        // Windows: no service facts (module docs).
        (_, Setup::NotInstalled | Setup::NotRunning | Setup::UnsafeService)
            if input.platform == Platform::Windows =>
        {
            "Rayfish not answering".into()
        }
        (_, Setup::NotInstalled) => "Rayfish not installed".into(),
        (_, Setup::NotRunning) => "Rayfish not running".into(),
        (_, Setup::OtherVersion { version, .. }) => {
            format!("Rayfish {} not supported", clean_name(version))
        }
        (_, Setup::UnsafeService) => "Rayfish service not safe to start".into(),
        (_, Setup::AppMode) if input.platform == Platform::Windows => "Rayfish in app mode".into(),
        (_, Setup::AppMode) => "managed by the Rayfish app".into(),
        (_, Setup::Problem(_)) => "Rayfish needs attention".into(),
        (_, Setup::Standby) => format!(
            "standby (mesh traffic off; peers still see {})",
            input.platform.this_device_lower()
        ),
    };
    match (&input.engine, input.platform) {
        (EngineState::Unreachable { .. }, Platform::Windows) => {
            format!("Nestwork — {base}; engine not answering")
        }
        (EngineState::Unreachable { .. }, Platform::Mac) => {
            format!("Nestwork — {base}; engine not running")
        }
        _ => format!("Nestwork — {base}"),
    }
}

fn clean_capped(s: &str, max: usize) -> String {
    let cleaned = clean_message(s);
    if cleaned.chars().count() <= max {
        return cleaned;
    }
    let mut cut: String = cleaned.chars().take(max).collect();
    cut.push('…');
    cut
}

// ---------------------------------------------------------------------------
// Idle checks
// ---------------------------------------------------------------------------

/// Where the menu's ping of one idle device stands (see [`IdleChecks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleCheck {
    /// A ping runs or waits for its turn, and no earlier answer still
    /// counts.
    Running,
    /// A reply came, less than [`IDLE_CHECK_VALID_FOR`] ago.
    Answered,
    /// No reply came (lost, refused or past [`IDLE_CHECK_TIMEOUT`]), less
    /// than [`IDLE_CHECK_VALID_FOR`] ago.
    NoAnswer,
}

/// The menu's own pings of idle devices (Rayfish `Idle`: no live link and
/// nothing checked), and the order they run in. When the menu opens,
/// nest-app calls [`IdleChecks::due`] and pings the machines it returns in
/// the background; when a ping ends it reports with [`IdleChecks::record`]
/// and pings the machines that returns. At most [`MAX_RUNNING_CHECKS`] run
/// at a time; the others wait in line, oldest first. The menu shows
/// [`IdleChecks::view`].
#[derive(Debug, Clone, Default)]
pub struct IdleChecks {
    entries: HashMap<String, CheckEntry>,
    /// Picked devices waiting for a free slot, oldest first.
    waiting: VecDeque<String>,
}

#[derive(Debug, Clone, Copy)]
struct CheckEntry {
    /// Picked for a ping then (the menu opened).
    picked: Instant,
    phase: Phase,
    /// The latest answer: (replied, when).
    result: Option<(bool, Instant)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// In line for a slot.
    Waiting,
    /// The ping started then and has not reported.
    Running(Instant),
    /// The ping reported.
    Done,
}

impl CheckEntry {
    /// Holds a slot: started, not reported, and not past its time limit
    /// plus [`IDLE_CHECK_GRACE`] (a lost ping frees its slot then).
    fn running(&self, now: Instant) -> bool {
        match self.phase {
            Phase::Running(started) => {
                now.saturating_duration_since(started) < IDLE_CHECK_TIMEOUT + IDLE_CHECK_GRACE
            }
            Phase::Waiting | Phase::Done => false,
        }
    }
}

/// Entries picked longer ago than this are dropped (devices that left the
/// list).
const IDLE_CHECK_FORGET: Duration = Duration::from_secs(600);

impl IdleChecks {
    pub fn new() -> Self {
        Self::default()
    }

    /// The menu opened at `now`: picks the idle devices `o` lists
    /// ([`idle_devices`]) that are due, each at most once per
    /// [`IDLE_CHECK_EVERY`], and returns the ones to ping now.
    pub fn due(&mut self, o: &Overview, now: Instant) -> Vec<Machine> {
        let ids: Vec<String> = idle_devices(o)
            .into_iter()
            .map(|m| m.endpoint_id.clone())
            .collect();
        let start = self.due_ids(&ids, now);
        self.machines_for(start, Some(o), now)
    }

    /// The ping of `id` ended at `now`: `replied` as [`idle_check_replied`]
    /// decided. Returns the machines to ping next, taken from `o` (the
    /// newest reading).
    pub fn record(
        &mut self,
        id: &str,
        replied: bool,
        o: Option<&Overview>,
        now: Instant,
    ) -> Vec<Machine> {
        let start = self.record_id(id, replied, now);
        self.machines_for(start, o, now)
    }

    /// Every device with a ping running or waiting, or an answer that
    /// still counts.
    pub fn view(&self, now: Instant) -> HashMap<String, IdleCheck> {
        self.entries
            .iter()
            .filter_map(|(id, e)| {
                let valid = e
                    .result
                    .filter(|(_, at)| now.saturating_duration_since(*at) < IDLE_CHECK_VALID_FOR);
                let state = match valid {
                    Some((true, _)) => IdleCheck::Answered,
                    Some((false, _)) => IdleCheck::NoAnswer,
                    None if e.phase == Phase::Waiting || e.running(now) => IdleCheck::Running,
                    None => return None,
                };
                Some((id.clone(), state))
            })
            .collect()
    }

    /// Of `ids`, puts the due ones in line (marked picked at `now`) and
    /// returns the ids to start now.
    fn due_ids(&mut self, ids: &[String], now: Instant) -> Vec<String> {
        self.entries
            .retain(|_, e| now.saturating_duration_since(e.picked) < IDLE_CHECK_FORGET);
        for id in ids {
            let skip = self.entries.get(id).is_some_and(|e| {
                e.phase == Phase::Waiting
                    || e.running(now)
                    || now.saturating_duration_since(e.picked) < IDLE_CHECK_EVERY
            });
            if skip {
                continue;
            }
            let result = self.entries.get(id).and_then(|e| e.result);
            self.entries.insert(
                id.clone(),
                CheckEntry {
                    picked: now,
                    phase: Phase::Waiting,
                    result,
                },
            );
            self.waiting.push_back(id.clone());
        }
        self.start_next(now)
    }

    /// The ping of `id` ended; returns the ids to start now. A report for a
    /// device whose ping is not running is ignored.
    fn record_id(&mut self, id: &str, replied: bool, now: Instant) -> Vec<String> {
        if let Some(e) = self.entries.get_mut(id)
            && matches!(e.phase, Phase::Running(_))
        {
            e.phase = Phase::Done;
            e.result = Some((replied, now));
        }
        self.start_next(now)
    }

    /// Fills the free slots from the line: the ids started at `now`.
    fn start_next(&mut self, now: Instant) -> Vec<String> {
        let running = self.entries.values().filter(|e| e.running(now)).count();
        let mut free = MAX_RUNNING_CHECKS.saturating_sub(running);
        let mut out = Vec::new();
        while free > 0 {
            let Some(id) = self.waiting.pop_front() else {
                break;
            };
            if let Some(e) = self.entries.get_mut(&id)
                && e.phase == Phase::Waiting
            {
                e.phase = Phase::Running(now);
                out.push(id);
                free -= 1;
            }
        }
        out
    }

    /// The machines for the started `ids`: each must still be an idle
    /// device `o` lists. One that is not (it left the list, or Rayfish now
    /// reports its state) is dropped without a result, and its slot goes
    /// to the next in line.
    fn machines_for(
        &mut self,
        ids: Vec<String>,
        o: Option<&Overview>,
        now: Instant,
    ) -> Vec<Machine> {
        let idle = o.map(idle_devices).unwrap_or_default();
        let mut ids: VecDeque<String> = ids.into();
        let mut out = Vec::new();
        while let Some(id) = ids.pop_front() {
            match idle.iter().find(|m| m.endpoint_id == id) {
                Some(m) => out.push((*m).clone()),
                None => {
                    self.entries.remove(&id);
                    ids.extend(self.start_next(now));
                }
            }
        }
        out
    }
}

/// What counts as an answer to an idle check: the `Ping` request finished
/// in time (`report` is `Some`) and at least one probe got a reply. An
/// error or the time limit (`None`) is no answer.
pub fn idle_check_replied(report: Option<&PingReport>) -> bool {
    report.is_some_and(|r| r.received() > 0)
}

// ---------------------------------------------------------------------------
// Dot images
// ---------------------------------------------------------------------------

/// Side of a dot image in pixels. muda draws a menu item image 18 points
/// high (muda-0.20.0 src/platform_impl/macos/mod.rs:1029, icon.rs:41-60), so
/// 36 px is sharp on a Retina screen.
pub const DOT_IMAGE_PX: u32 = 36;

/// RGBA pixels (row by row, [`DOT_IMAGE_PX`] square) of `dot`: a circle 16
/// px across in the middle, edges smoothed; the rest transparent.
pub fn dot_rgba(dot: Dot) -> Vec<u8> {
    // systemGreen / systemGray (light appearance).
    let (r, g, b) = match dot {
        Dot::Green => (0x34, 0xc7, 0x59),
        Dot::Grey | Dot::Ring => (0x8e, 0x8e, 0x93),
    };
    let size = DOT_IMAGE_PX as usize;
    let center = DOT_IMAGE_PX as f64 / 2.0;
    let outer = 8.0;
    let inner = if dot == Dot::Ring { 5.5 } else { 0.0 };
    let mut px = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f64 + 0.5 - center;
            let dy = y as f64 + 0.5 - center;
            let d = (dx * dx + dy * dy).sqrt();
            // Coverage of the pixel by the disc (or ring), 0..=1.
            let out_cover = (outer + 0.5 - d).clamp(0.0, 1.0);
            let in_cover = if inner > 0.0 {
                (inner + 0.5 - d).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let a = ((out_cover - in_cover).max(0.0) * 255.0).round() as u8;
            px.extend_from_slice(&[r, g, b, a]);
        }
    }
    px
}

// ---------------------------------------------------------------------------
// Pending toggle
// ---------------------------------------------------------------------------

/// A Connected change Rayfish accepted at `since` that no reading shows yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingToggle {
    pub wanted: bool,
    pub since: Instant,
}

impl PendingToggle {
    /// What is left of `pending` given the reading's `active` (`None`: no
    /// Rayfish reading) at `now`: cleared once the reading matches the wanted
    /// state, or once [`PENDING_TOGGLE_FOR`] has passed (the reading is then
    /// shown as it is, even if it disagrees).
    pub fn settle(pending: Option<Self>, active: Option<bool>, now: Instant) -> Option<Self> {
        pending.filter(|p| {
            active != Some(p.wanted) && now.saturating_duration_since(p.since) < PENDING_TOGGLE_FOR
        })
    }
}

// ---------------------------------------------------------------------------
// In-flight guard
// ---------------------------------------------------------------------------

/// At most one operation at a time (the Connected toggle): a second click
/// while one runs is ignored, not queued.
#[derive(Debug, Clone, Default)]
pub struct InFlight(Arc<AtomicBool>);

/// Held while the operation runs; dropping it (also on panic or
/// cancellation) frees the slot.
#[derive(Debug)]
pub struct InFlightGuard(Arc<AtomicBool>);

impl InFlight {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the slot, or `None` when an operation already runs.
    pub fn try_start(&self) -> Option<InFlightGuard> {
        self.0
            .compare_exchange(false, true, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
            .ok()
            .map(|_| InFlightGuard(self.0.clone()))
    }

    pub fn busy(&self) -> bool {
        self.0.load(AtomicOrdering::Acquire)
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, AtomicOrdering::Release);
    }
}

#[cfg(test)]
mod tests;
