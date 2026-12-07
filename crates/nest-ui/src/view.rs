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
//! `Setup` is the menu's summary of the Rayfish install state. There is one
//! detection, S-M3's [`crate::setup::detect`]: [`Setup::detect`] feeds it the
//! local facts and what the engine's (or the app's own) `Status` read said,
//! and maps the [`SetupState`] onto `Setup` ([`Setup::of`]).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use nest_core::engine::EngineView;
use nest_core::ray::model::{Conn, Machine, Online, Overview, clean_message, clean_name};
use nest_core::ray::mutate::check_ray_label;

use crate::setup::{Arch, RayProbe, Refusal, ServiceFacts, SetupFacts, SetupState, SocketFact};

/// Approvals window logic (S-M8).
pub mod approvals;
/// Invite window logic (S-M7).
pub mod invite;

/// The Rayfish version this Nestwork is built against: one pin, in
/// [`crate::install::RAYFISH_VERSION`] (next to the binary hashes).
pub const SUPPORTED_RAYFISH: &str = crate::install::RAYFISH_VERSION;

/// Device rows shown at most; the rest are summed up in one row.
pub const MAX_DEVICE_ROWS: usize = 25;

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
}

/// Everything [`MenuModel::build`] looks at.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuInput {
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
    Approvals,
    AddDevice,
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
        }
    }
}

/// The whole tray menu plus the icon's tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub rows: Vec<Row>,
    pub tooltip: String,
}

impl MenuModel {
    /// Build the menu for `input`. Pure.
    pub fn build(input: &MenuInput) -> MenuModel {
        let overview = input.engine.overview();
        let mut sections: Vec<Vec<Row>> = Vec::new();

        sections.push(status_section(input, overview));
        if let Some(o) = overview {
            sections.push(device_section(o, input));
        }
        sections.push(action_section(input, overview));
        sections.push(footer_section(input, overview));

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
    /// `[x]`/`[ ]` for check items, `>` for submenus (children indented),
    /// `(disabled)` and `=> action` at the end.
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
                let _ = write!(out, "{indent}{mark}{}", r.label);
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

fn status_section(input: &MenuInput, overview: Option<&Overview>) -> Vec<Row> {
    let mut rows = Vec::new();
    let active = overview.is_some_and(|o| o.active);
    rows.push(match input.pending_connected {
        // Accepted, not visible in a reading yet: show where it is going.
        Some(wanted) => Row {
            id: "connected".into(),
            kind: RowKind::Check(wanted),
            label: if wanted {
                "Connecting…"
            } else {
                "Disconnecting…"
            }
            .into(),
            enabled: false,
            action: Some(Action::SetConnected(!wanted)),
            children: Vec::new(),
        },
        None => Row {
            id: "connected".into(),
            kind: RowKind::Check(active),
            label: "Connected".into(),
            enabled: toggle_allowed(input, overview) && !input.toggle_busy,
            action: Some(Action::SetConnected(!active)),
            children: Vec::new(),
        },
    });
    if let Some(e) = &input.toggle_error {
        rows.push(Row::info(
            "toggle-error",
            format!("Could not change: {}", clean_capped(e, MAX_ERROR_CHARS)),
        ));
    }

    if input.engine == EngineState::Unknown {
        rows.push(Row::info("state", "Starting…"));
        return rows;
    }

    let (line, step): (String, Option<(&str, OpenKind)>) = match &input.setup {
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
            "Standby: mesh traffic off; peers still see this Mac".into(),
            None,
        ),
    };
    if !line.is_empty() {
        rows.push(Row::info("state", line));
    }
    if let Some((label, kind)) = step {
        rows.push(Row::item("state-action", label, Some(Action::Open(kind))));
    }

    if let EngineState::Unreachable { .. } = input.engine {
        rows.push(Row::info("engine", "Nestwork engine is not running"));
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

    if let Some(o) = overview {
        if o.networks.is_empty() {
            rows.push(Row::info("this-mac", "Not on a network yet"));
        } else {
            rows.push(this_mac_row(o));
        }
    }
    rows
}

fn this_mac_row(o: &Overview) -> Row {
    let host = o.my_hostname();
    let first = &o.networks[0];
    let label = format!(
        "This Mac: {} — {}",
        host.map_or_else(|| clean_name(&o.short_id), clean_name),
        first.my_ipv6
    );
    let targets: Vec<(&str, Option<&str>, std::net::Ipv6Addr)> = o
        .networks
        .iter()
        .map(|n| {
            (
                n.name.as_str(),
                n.my_hostname.as_deref().or(host),
                n.my_ipv6,
            )
        })
        .collect();
    Row::submenu("this-mac", label, copy_rows("this-mac", &targets))
}

/// "Copy name" / "Copy IPv6 address" rows for each `(network, hostname,
/// address)`; with more than one network each label names it.
fn copy_rows(prefix: &str, targets: &[(&str, Option<&str>, std::net::Ipv6Addr)]) -> Vec<Row> {
    let many = targets.len() > 1;
    let mut rows = Vec::new();
    for (i, (net, host, ip)) in targets.iter().enumerate() {
        let on = if many {
            format!(" on {}", clean_name(net))
        } else {
            String::new()
        };
        if let Some(name) = host.and_then(|h| mesh_name(h, net)) {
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

/// `<host>.<network>.ray`, the Magic DNS name Rayfish answers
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

fn device_section(o: &Overview, input: &MenuInput) -> Vec<Row> {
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

    // Names shown more than once (case-insensitive, as cut for display) get
    // the short id.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for m in &o.machines {
        *seen.entry(m.display_name().to_lowercase()).or_default() += 1;
    }
    let shown = &o.machines[..o.machines.len().min(MAX_DEVICE_ROWS)];

    // One section per network, in daemon order; a machine on several
    // networks is listed once, under its first (`Machine::networks` keeps
    // daemon order).
    let mut placed = vec![false; shown.len()];
    for (n, net) in o.networks.iter().enumerate() {
        rows.push(Row::info(
            format!("net/{n}"),
            format!("Devices on {}", clean_name(&net.name)),
        ));
        let mut any = false;
        for (i, m) in shown.iter().enumerate() {
            if !placed[i] && m.networks.first().is_some_and(|f| f.name == net.name) {
                placed[i] = true;
                any = true;
                rows.push(device_row(i, m, &seen));
            }
        }
        if !any {
            rows.push(Row::info(format!("net/{n}/empty"), "No other devices"));
        }
    }
    // Machines whose first network is not in the list (not from Rayfish,
    // but the view crossed a socket): still shown, never dropped silently.
    if placed.iter().any(|p| !p) {
        rows.push(Row::info("net/other", "Other devices"));
        for (i, m) in shown.iter().enumerate() {
            if !placed[i] {
                rows.push(device_row(i, m, &seen));
            }
        }
    }

    let total = match &input.engine {
        EngineState::Reachable(v) if v.truncated => v.total_machines.max(o.machines.len()),
        _ => o.machines.len(),
    };
    if total > shown.len() {
        rows.push(Row::info(
            "more",
            format!(
                "{} more devices — run `nestwork peers`",
                total - shown.len()
            ),
        ));
    }
    rows
}

fn device_row(i: usize, m: &Machine, seen: &HashMap<String, usize>) -> Row {
    let name = m.display_name();
    let dup = seen.get(&name.to_lowercase()).copied().unwrap_or(0) > 1;
    let name = if dup {
        format!("{name} ({})", clean_name(&m.short_id))
    } else {
        name
    };
    let (dot, state) = match m.state {
        Online::Online => (
            "●",
            match m.conn {
                Some(Conn::Direct) => "direct",
                Some(Conn::Relay) => "relay",
                Some(Conn::Tor) => "tor",
                Some(Conn::Unknown) | None => "online",
            },
        ),
        Online::Unknown => ("◐", "idle"),
        Online::Offline => ("○", "offline"),
    };
    let targets: Vec<(&str, Option<&str>, std::net::Ipv6Addr)> = m
        .networks
        .iter()
        .map(|n| (n.name.as_str(), m.hostname.as_deref(), n.ipv6))
        .collect();
    let prefix = format!("dev/{i}");
    let children = copy_rows(&prefix, &targets);
    Row::submenu(prefix, format!("{dot} {name} — {state}"), children)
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

fn footer_section(input: &MenuInput, overview: Option<&Overview>) -> Vec<Row> {
    let login = input.open_at_login;
    let mut version = format!("Nestwork {}", clean_name(&input.app_version));
    if let Some(o) = overview {
        let _ = write!(version, " · Rayfish {}", clean_name(&o.daemon_version));
    }
    let mut rows = vec![Row {
        id: "login".into(),
        kind: RowKind::Check(login == Some(true)),
        label: "Open at login".into(),
        enabled: login.is_some() && !input.login_busy,
        action: Some(Action::SetOpenAtLogin(login != Some(true))),
        children: Vec::new(),
    }];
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

fn tooltip(input: &MenuInput) -> String {
    let base = match (&input.engine, &input.setup) {
        (EngineState::Unknown, _) => return "Nestwork".into(),
        (_, Setup::Ready) => "connected".to_string(),
        (_, Setup::NotInstalled) => "Rayfish not installed".into(),
        (_, Setup::NotRunning) => "Rayfish not running".into(),
        (_, Setup::OtherVersion { version, .. }) => {
            format!("Rayfish {} not supported", clean_name(version))
        }
        (_, Setup::UnsafeService) => "Rayfish service not safe to start".into(),
        (_, Setup::AppMode) => "managed by the Rayfish app".into(),
        (_, Setup::Problem(_)) => "Rayfish needs attention".into(),
        (_, Setup::Standby) => "standby (mesh traffic off; peers still see this Mac)".into(),
    };
    match input.engine {
        EngineState::Unreachable { .. } => format!("Nestwork — {base}; engine not running"),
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
