//! Main window logic (M-R2, "Open Nestwork…"): what the device list shows,
//! each device's detail, the window's Ping, its Connected switch and the
//! Add-a-device page. nest-app's `commands/main_window.rs` only wires these
//! to Tauri.
//!
//! The Add a device page (M-R4) holds the invite flow (`super::invite`)
//! when this computer is on a network, and the setup flow's join step
//! (`crate::setup::flow`, [`crate::setup::flow::Entry::AddDevice`]) when it
//! is on none; [`AddView`] says which.
//!
//! The window shows the same reading as the menu: [`MainView::build`] takes
//! the menu's own [`MenuInput`], so a device has the same state word, dot,
//! `.ray` name and link line in both. Peer- and daemon-supplied text passes
//! through `clean_name` / `clean_message` as in the menu; the page inserts
//! every string with `textContent`.
//!
//! The page never sends text that ends up on the clipboard or in a Rayfish
//! request: it sends a device key (a full endpoint id, checked here) and
//! picks a copy target by kind and index; the text comes from the view Rust
//! built ([`MainView::copy_text`]), and the machine to ping from the
//! reading ([`ping_target`]).
//!
//! Files (F-1, [`files`]): the Files page and a device's "Send files"
//! area. Dropped files' paths stay in Rust; the page sends a drop number
//! and a device key ([`send_target`]), or an offer id the reading lists.
//!
//! Rename (R-1, [`rename`]): this computer's row offers Rename
//! ([`DeviceView::rename`]); the page sends the typed text only.
//!
//! Coordinators (C-1, [`coordinator`]): every device that holds a network's
//! key says so ([`DeviceView::coordinator`]); on a network this computer
//! coordinates, another device's page offers Make coordinator
//! ([`DeviceView::coordinate`]); the page sends a device key and a network
//! name this view shows.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use nest_core::ray::client::{DEFAULT_TIMEOUT, ping_timeout};
use nest_core::ray::model::{Machine, Overview, PingReport, clean_message, clean_name};
use nest_core::services::device_os::DeviceOs;
use serde::{Deserialize, Serialize};

use self::files::{DropView, FileActions, FilesView, SendLine};
use super::invite::INVITE_EXPIRY;
use super::{
    DnsNames, Dot, EngineState, MAX_PENDING_JOIN_ROWS, MAX_RUNNING_CHECKS, MenuInput, Platform,
    clean_capped, conn_label, copy_ipv6, device_groups, device_name, device_state, engine_down,
    link_line, name_counts, rtt_text, setup_step, switch_row, toggle_error_line,
};

/// The window's files: the Files page, drops and sends (F-1).
pub mod files;

/// Rename this computer (R-1).
pub mod rename;

/// Make another device a coordinator (C-1).
pub mod coordinator;

/// The main window's label; its commands refuse every other window.
pub const WINDOW_LABEL: &str = "main";

/// The main window's title.
pub const WINDOW_TITLE: &str = "Nestwork";

/// Probes in one Ping from the window (one Rayfish `Ping` request).
pub const PING_PROBES: u32 = 5;

/// Gap between two probes of one Ping.
pub const PING_INTERVAL: Duration = Duration::from_millis(500);

/// A started Ping that never reports (its task was lost) stops counting as
/// running this long after [`ping_limit`], so the button works again.
pub const PING_GRACE: Duration = Duration::from_secs(2);

/// Longest error line shown in the window (characters).
pub const MAX_ERROR_CHARS: usize = 200;

/// Time limit of a whole Ping from the window: the one `RayClient::ping`
/// itself applies to the exchange (connect, dial, every probe) with the
/// client's default timeout. nest-app waits at most this long on top.
pub fn ping_limit() -> Duration {
    ping_timeout(DEFAULT_TIMEOUT, PING_PROBES, PING_INTERVAL)
}

// ---------------------------------------------------------------------------
// What the page gets
// ---------------------------------------------------------------------------

/// Which page of the window to show (from the page: which one it shows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    Devices,
    AddDevice,
    /// Files waiting for this computer, queued sends, transfers (F-1).
    Files,
}

/// One message from Rust to the page (through the window's channel).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MainPush {
    /// The whole view, as it is now.
    View { view: Box<MainView> },
    /// Switch to this page (the menu asked for it).
    Show { page: Page },
    /// Files are dragged over the window (true) or no longer (false).
    Drag { over: bool },
    /// Files were dropped at (`x`, `y`) in the page's CSS pixels
    /// ([`files::drop_point`]) and staged as drop `drop` (F-2): the page
    /// sends it to the device row under the point, else to the device
    /// shown, else keeps it with a "Send to" choice.
    Dropped { drop: u64, x: i32, y: i32 },
}

/// Everything the window shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MainView {
    /// The switch row's line: "Connected", "Disconnected", …
    pub status: String,
    /// The switch is on (Rayfish's data plane is up, or going up).
    pub connected: bool,
    /// The switch can be clicked: exactly when the menu's switch can.
    pub switch_enabled: bool,
    /// Why the last switch click failed, as the menu says it.
    pub toggle_error: Option<String>,
    /// Lines about the state of Rayfish and the engine, as in the menu.
    pub notices: Vec<String>,
    /// This computer ("This Mac" / "This PC"), at the top of the list (when
    /// Rayfish was read).
    pub this_device: Option<DeviceView>,
    /// The other devices, grouped by network like the menu.
    pub groups: Vec<GroupView>,
    /// The Add-a-device page.
    pub add: AddView,
    /// The Files page (F-1).
    pub files: FilesView,
    /// Files waiting for this computer (the sidebar's count).
    pub files_waiting: usize,
    /// Files dropped on the window, not sent yet.
    pub drop: Option<DropView>,
    /// Files sent from this window, newest first (each names its device).
    pub sends: Vec<SendLine>,
}

/// One network's devices (or "Other devices").
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupView {
    /// "Devices on home" / "Other devices".
    pub title: String,
    /// "No other devices", when the network lists none.
    pub empty: Option<String>,
    /// In the reading's order (by name).
    pub devices: Vec<DeviceView>,
    /// "N more devices — run `nestwork peers`" past the list's limit.
    pub more: Option<String>,
}

/// One device: its row in the list and its detail.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeviceView {
    /// Its full Rayfish endpoint id: what the page sends back.
    pub key: String,
    /// This is this computer.
    pub this_device: bool,
    /// Its shown name (with the short id when another device shows the
    /// same name).
    pub name: String,
    /// Its `.ray` name on the network it is listed under, when the menu's
    /// rule shows one.
    pub ray_name: Option<String>,
    /// "Connected", "Not connected", "Checking…", "Not checked" (as in the
    /// menu), or "This Mac" / "This PC" ([`Platform::this_device`]).
    pub state: String,
    /// "green", "grey", "ring" (as in the menu), or "self".
    pub dot: &'static str,
    /// What Rayfish says about the link, or what the menu's ping found (as
    /// in the device's submenu). None for this computer.
    pub link: Option<String>,
    /// Its `.ray` name and mesh IPv6 address on each network.
    pub addresses: Vec<AddressView>,
    /// The networks it is on, each with "(coordinator)" when it holds that
    /// network's key.
    pub networks: Vec<String>,
    /// Rayfish's short id.
    pub short_id: String,
    /// Lowercase text the search box matches: names, addresses, short id.
    pub search: String,
    /// The Ping section (None for this computer).
    pub ping: Option<PingView>,
    /// M-R6: the icon of its operating system, as reported by its Nestwork
    /// (M-R5; this computer: this build's), in the list row and the detail
    /// header. The plain computer when it reported another OS or did not
    /// answer (no Nestwork or an older one there, the port not open to this
    /// computer, standby, a firewall, any error); never guessed from names.
    pub os_icon: OsIcon,
    /// The detail pane's line for it ("System: Windows").
    pub system: Option<String>,
    /// R-1: Rename is offered, with this text in the field to start from
    /// (its current name, empty when Rayfish lists none). Only this
    /// computer, and only when it is on a network; None for every other
    /// device (a device renames only itself).
    pub rename: Option<String>,
    /// C-1: it holds the key of at least one of its networks (this computer
    /// too): the list and its page say "Coordinator".
    pub coordinator: bool,
    /// C-1: Make coordinator, one per network this computer coordinates
    /// and the device is on without the key ([`coordinator::Grants::apply`]
    /// fills it). Empty for this computer.
    pub coordinate: Vec<coordinator::CoordinateView>,
    /// C-1: what the last coordinator change on it did.
    pub coordinator_note: Option<coordinator::CoordinatorNote>,
}

/// Which OS icon a device shows ([`os_icon`]). The page draws `kind` as
/// inline SVG and gives it `label` as its accessible name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OsIcon {
    /// `macos` (an apple), `windows` (four panes), `linux` (a penguin) or
    /// `computer` (a plain computer: another OS, or no answer).
    pub kind: &'static str,
    /// "macOS", "Windows", "Linux", "Other system" or "Unknown system".
    pub label: &'static str,
}

/// The icon for a device's OS answer: one per known OS; the plain computer
/// for [`DeviceOs::Other`] ("Other system") and for no answer or a word
/// this build does not know ("Unknown system").
pub const fn os_icon(os: Option<DeviceOs>) -> OsIcon {
    let (kind, label) = match os {
        Some(DeviceOs::Macos) => ("macos", "macOS"),
        Some(DeviceOs::Windows) => ("windows", "Windows"),
        Some(DeviceOs::Linux) => ("linux", "Linux"),
        Some(DeviceOs::Other) => ("computer", "Other system"),
        Some(DeviceOs::Unknown) | None => ("computer", "Unknown system"),
    };
    OsIcon { kind, label }
}

/// One network's name and address of a device.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AddressView {
    pub network: String,
    pub ray_name: Option<String>,
    pub ipv6: String,
}

/// The Ping action of a device (M-R7: one result beside the button, the
/// probes behind a "Ping details" disclosure).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PingView {
    /// A Ping runs: the button is disabled.
    pub running: bool,
    /// The button's label.
    pub button: String,
    /// One short result beside the button: "9 ms", "9 ms · 2 of 5 lost",
    /// "No reply", or why there is none. None before the first Ping and
    /// while one runs (the button says "Pinging…").
    pub result: Option<String>,
    /// `result` says the Ping failed (shown as an error).
    pub failed: bool,
    /// What Rayfish reported, for the "Ping details" disclosure.
    pub details: Option<PingDetails>,
}

/// The probes of a Ping report, behind the "Ping details" disclosure.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PingDetails {
    /// "5 of 5 probes answered (0% lost); round trip min …, avg …, max …."
    pub summary: String,
    /// The link Rayfish says the probes used, and the network.
    pub via: Option<String>,
    /// One line per probe.
    pub lines: Vec<String>,
    /// Round trip of each probe in ms, `None` for no reply (the chart).
    pub bars: Vec<Option<f64>>,
}

/// The Add-a-device page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AddView {
    /// One short line: what to do now, or the state.
    pub text: String,
    /// The page's (i) help: how an invite is used on the other device
    /// (M-R7: moved out of the page's text). None: no help control.
    pub help: Option<String>,
    /// Which flow the page shows.
    pub mode: AddMode,
}

/// What the Add-a-device page shows (M-R4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddMode {
    /// The invite flow: this computer is on a network.
    Invite,
    /// The join flow (paste a code, or create a network): it is on none.
    Join,
    /// Neither: Rayfish's status is not known (only the text).
    Wait,
}

/// The Add a device page as the window's page reported it (M-R4), and
/// whether its secrets may live: the join flow while the page is shown,
/// the invite code while it is shown with the invite part (the view asks
/// for [`AddMode::Invite`]). nest-app keeps one per window and acts on what
/// these methods return.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AddPage {
    shown: bool,
}

/// What a report changed for the Add page's secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddChange {
    /// The page is shown now: start a fresh join flow (and invite session,
    /// when [`AddPage::invite_live`]).
    Shown,
    /// The page is no longer shown: drop the invite code and the join flow.
    Left,
    /// Nothing changed (the page that was shown is shown again).
    Same,
}

impl AddPage {
    /// The page reports it shows `page`.
    pub fn page(&mut self, page: Page) -> AddChange {
        let shown = page == Page::AddDevice;
        match (std::mem::replace(&mut self.shown, shown), shown) {
            (false, true) => AddChange::Shown,
            (true, false) => AddChange::Left,
            _ => AddChange::Same,
        }
    }

    /// A new page instance subscribed (a reload): what the old one showed
    /// is gone, so the page counts as left until the new one reports.
    pub fn reloaded(&mut self) -> AddChange {
        if std::mem::take(&mut self.shown) {
            AddChange::Left
        } else {
            AddChange::Same
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Whether an invite code may be kept: the page is shown and the last
    /// view (`None`: none yet) asks for the invite part.
    pub fn invite_live(&self, mode: Option<AddMode>) -> bool {
        self.shown && mode == Some(AddMode::Invite)
    }
}

/// Which text a Copy button copies (from the page: `"name"` or `"ipv6"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CopyKind {
    /// The `.ray` name.
    Name,
    /// The IPv6 address.
    Ipv6,
}

// ---------------------------------------------------------------------------
// Building the view
// ---------------------------------------------------------------------------

impl MainView {
    /// The view for the menu's `input` and the window's `pings` at `now`,
    /// with no file actions and no folder to accept into.
    pub fn build(input: &MenuInput, pings: &Pings, now: Instant) -> MainView {
        Self::build_with_files(input, pings, &FileActions::new(), None, now)
    }

    /// [`MainView::build`] with the window's file actions and the folder
    /// accepted files go to (`None`: unknown, accepting is off).
    pub fn build_with_files(
        input: &MenuInput,
        pings: &Pings,
        files: &FileActions,
        folder: Option<&str>,
        now: Instant,
    ) -> MainView {
        let overview = input.engine.overview();
        let switch = switch_row(input, overview);
        let mut view = MainView {
            status: switch.line,
            connected: switch.on,
            switch_enabled: switch.enabled,
            toggle_error: toggle_error_line(input),
            notices: notices(input, overview),
            this_device: None,
            groups: Vec::new(),
            add: add_view(input, overview),
            files: files.page(&input.files, folder, &input.engine, now),
            files_waiting: files::waiting_count(&input.files, &input.engine),
            drop: files.drop_view(),
            sends: files.send_lines(),
        };
        let Some(o) = overview else {
            return view;
        };
        let names = DnsNames::of(o);
        view.this_device = Some(this_device(o, &names, input.platform));
        let seen = name_counts(o);
        for group in device_groups(o) {
            let (title, empty) = match group.network {
                Some(n) => (
                    format!("Devices on {}", clean_name(&o.networks[n].name)),
                    group
                        .listed
                        .is_empty()
                        .then(|| "No other devices".to_owned()),
                ),
                None => ("Other devices".to_owned(), None),
            };
            let devices = group
                .listed
                .iter()
                .map(|m| device(m, &seen, &names, input, pings, now))
                .collect();
            view.groups.push(GroupView {
                title,
                empty,
                devices,
                more: (group.hidden > 0).then(|| more_devices(group.hidden)),
            });
        }
        view
    }

    /// The device with `key` (this computer included).
    pub fn device(&self, key: &str) -> Option<&DeviceView> {
        self.this_device
            .iter()
            .chain(self.groups.iter().flat_map(|g| &g.devices))
            .find(|d| d.key == key)
    }

    /// The text the Copy button `what` ([`CopyKind`]) of address
    /// `index` of device `key` copies: exactly a `.ray` name or an address
    /// this view shows. Errors are fixed texts (never the arguments).
    pub fn copy_text(&self, key: &str, what: CopyKind, index: usize) -> Result<String, String> {
        let key = check_device_key(key)?;
        let device = self
            .device(key)
            .ok_or_else(|| "That device is not in the list (any more).".to_owned())?;
        let address = device
            .addresses
            .get(index)
            .ok_or_else(|| "That address is not in the list (any more).".to_owned())?;
        match what {
            CopyKind::Name => address
                .ray_name
                .clone()
                .ok_or_else(|| "That device has no .ray name on that network.".to_owned()),
            CopyKind::Ipv6 => Ok(address.ipv6.clone()),
        }
    }

    /// Which flow the Add-a-device page shows.
    pub fn add_mode(&self) -> AddMode {
        self.add.mode
    }

    /// Whether a click on the switch asking for `up` may run now: the
    /// switch can be clicked and `up` is the other state (the menu's
    /// switch asks for exactly that).
    pub fn switch_allows(&self, up: bool) -> bool {
        self.switch_enabled && up != self.connected
    }
}

/// The lines about Rayfish and the engine: what the menu says, in the same
/// words.
fn notices(input: &MenuInput, overview: Option<&Overview>) -> Vec<String> {
    let mut out = Vec::new();
    if input.engine == EngineState::Unknown {
        return out;
    }
    let (line, _) = setup_step(&input.setup, input.platform);
    if !line.is_empty() {
        out.push(line);
    }
    if let EngineState::Unreachable { .. } = input.engine {
        out.push(engine_down(input.platform).to_owned());
    }
    let Some(o) = overview else {
        out.push("No reading of Rayfish's status, so no devices are listed".to_owned());
        return out;
    };
    for net in o.pending_networks.iter().take(MAX_PENDING_JOIN_ROWS) {
        out.push(format!("Waiting to be admitted to {}…", clean_name(net)));
    }
    if o.pending_networks.len() > MAX_PENDING_JOIN_ROWS {
        out.push(format!(
            "…and {} more networks",
            o.pending_networks.len() - MAX_PENDING_JOIN_ROWS
        ));
    }
    if o.networks.is_empty() {
        out.push(format!(
            "{} is not on a network yet",
            input.platform.this_device()
        ));
    }
    if let EngineState::Reachable(v) = &input.engine
        && v.truncated
        && v.total_machines > o.machines.len()
    {
        out.push(more_devices(v.total_machines - o.machines.len()));
    }
    out
}

fn more_devices(n: usize) -> String {
    format!("{n} more devices — run `nestwork peers`")
}

fn add_view(input: &MenuInput, overview: Option<&Overview>) -> AddView {
    let this = input.platform.this_device();
    match overview {
        Some(o) if !o.networks.is_empty() => AddView {
            text: "Create an invite, then enter its code on the new device.".to_owned(),
            help: Some(invite_help()),
            mode: AddMode::Invite,
        },
        Some(_) => AddView {
            text: format!("{this} is not on a network yet."),
            help: None,
            mode: AddMode::Join,
        },
        None => AddView {
            text: if input.engine == EngineState::Unknown {
                "Reading Rayfish's status…".to_owned()
            } else {
                "Nestwork cannot read Rayfish's status now.".to_owned()
            },
            help: None,
            mode: AddMode::Wait,
        },
    }
}

/// The Add page's (i) help in invite mode.
pub fn invite_help() -> String {
    format!(
        "On the new device, choose Join a network… in Nestwork's menu and paste the code, or run “nestwork join” there. A code works once and expires in {} hours. Share it only with the person setting up that device; it shows only while this page is open.",
        INVITE_EXPIRY.as_secs() / 3_600
    )
}

fn dot_name(dot: Dot) -> &'static str {
    match dot {
        Dot::Green => "green",
        Dot::Grey => "grey",
        Dot::Ring => "ring",
    }
}

fn search_text(name: &str, short_id: &str, addresses: &[AddressView]) -> String {
    let mut parts = vec![name.to_owned(), short_id.to_owned()];
    for a in addresses {
        parts.extend(a.ray_name.clone());
        parts.push(a.ipv6.clone());
    }
    parts.join(" ").to_lowercase()
}

fn this_device(o: &Overview, names: &DnsNames, platform: Platform) -> DeviceView {
    let name = o
        .my_hostname()
        .map_or_else(|| clean_name(&o.short_id), clean_name);
    let addresses: Vec<AddressView> = o
        .networks
        .iter()
        .map(|n| AddressView {
            network: clean_name(&n.name),
            ray_name: names.name(n.my_hostname.as_deref(), &n.name),
            ipv6: copy_ipv6(n.my_ipv6),
        })
        .collect();
    let short_id = clean_name(&o.short_id);
    DeviceView {
        key: o.endpoint_id.clone(),
        this_device: true,
        search: search_text(&name, &short_id, &addresses),
        ray_name: addresses.first().and_then(|a| a.ray_name.clone()),
        name,
        state: platform.this_device().to_owned(),
        dot: "self",
        link: None,
        networks: o
            .networks
            .iter()
            .map(|n| network_label(&n.name, n.is_coordinator()))
            .collect(),
        addresses,
        short_id,
        ping: None,
        os_icon: os_icon(Some(DeviceOs::current())),
        system: system_line(Some(DeviceOs::current())),
        rename: (!o.networks.is_empty())
            .then(|| o.my_hostname().map(clean_name).unwrap_or_default()),
        coordinator: o.networks.iter().any(|n| n.is_coordinator()),
        coordinate: Vec::new(),
        coordinator_note: None,
    }
}

/// The word for a device's OS answer.
pub fn os_word(os: Option<DeviceOs>) -> Option<String> {
    os.and_then(DeviceOs::label).map(str::to_owned)
}

/// The detail pane's line for a device's OS answer.
pub fn system_line(os: Option<DeviceOs>) -> Option<String> {
    os_word(os).map(|w| format!("System: {w}"))
}

/// What the engine's view says the peer `id` answered (M-R5); nothing
/// without an engine view (the app's own Rayfish reading has no answers).
fn peer_os(input: &MenuInput, id: &str) -> Option<DeviceOs> {
    match &input.engine {
        EngineState::Reachable(v) => v.peer_os.get(id).copied(),
        _ => None,
    }
}

fn network_label(name: &str, coordinator: bool) -> String {
    if coordinator {
        format!("{} (coordinator)", clean_name(name))
    } else {
        clean_name(name)
    }
}

fn device(
    m: &Machine,
    seen: &HashMap<String, usize>,
    names: &DnsNames,
    input: &MenuInput,
    pings: &Pings,
    now: Instant,
) -> DeviceView {
    let name = device_name(m, seen);
    let state = device_state(m, &input.idle_checks);
    let addresses: Vec<AddressView> = m
        .networks
        .iter()
        .map(|n| AddressView {
            network: clean_name(&n.name),
            ray_name: names.name(n.hostname.as_deref(), &n.name),
            ipv6: copy_ipv6(n.ipv6),
        })
        .collect();
    let short_id = clean_name(&m.short_id);
    DeviceView {
        key: m.endpoint_id.clone(),
        this_device: false,
        search: search_text(&name, &short_id, &addresses),
        // The network it is listed under: its first (as in the menu).
        ray_name: addresses.first().and_then(|a| a.ray_name.clone()),
        name,
        state: state.label().to_owned(),
        dot: dot_name(state.dot()),
        link: Some(link_line(m, state)),
        networks: m
            .networks
            .iter()
            .map(|n| network_label(&n.name, n.is_coordinator))
            .collect(),
        addresses,
        short_id,
        ping: Some(pings.view(&m.endpoint_id, now)),
        os_icon: os_icon(peer_os(input, &m.endpoint_id)),
        system: system_line(peer_os(input, &m.endpoint_id)),
        rename: None,
        coordinator: m.is_coordinator,
        coordinate: Vec::new(),
        coordinator_note: None,
    }
}

// ---------------------------------------------------------------------------
// Arguments from the page
// ---------------------------------------------------------------------------

/// A device key from the page: a full Rayfish endpoint id (64 lowercase hex
/// characters, how [`Overview`] writes it). The value is never echoed.
pub fn check_device_key(key: &str) -> Result<&str, String> {
    if key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(key)
    } else {
        Err("That is not a device id.".to_owned())
    }
}

/// The machine with endpoint id `key` in the reading `o`: what the window
/// pings (never this computer).
pub fn ping_target<'a>(o: Option<&'a Overview>, key: &str) -> Result<&'a Machine, String> {
    let key = check_device_key(key)?;
    let o = o.ok_or_else(|| "No reading of Rayfish's status; nothing to ping.".to_owned())?;
    o.machines
        .iter()
        .find(|m| m.endpoint_id == key)
        .ok_or_else(|| "That device is not in the list (any more).".to_owned())
}

/// The machine with endpoint id `key` in the reading `o`: where the
/// window sends dropped files (never this computer).
pub fn send_target<'a>(o: Option<&'a Overview>, key: &str) -> Result<&'a Machine, String> {
    let key = check_device_key(key)?;
    let o = o.ok_or_else(|| "No reading of Rayfish's status; nothing was sent.".to_owned())?;
    if key == o.endpoint_id {
        return Err("Those files are already on this computer; nothing was sent.".to_owned());
    }
    o.machines
        .iter()
        .find(|m| m.endpoint_id == key)
        .ok_or_else(|| "That device is not in the list (any more); nothing was sent.".to_owned())
}

// ---------------------------------------------------------------------------
// Pings
// ---------------------------------------------------------------------------

/// The window's pings, by full endpoint id: at most one runs per device,
/// and at most [`MAX_RUNNING_PINGS`] in all (one Rayfish connection each).
/// nest-app calls [`Pings::start`] on a click and [`Pings::finish`] when
/// the Rayfish request ends; a second click on a device whose ping runs is
/// ignored, and a click while the limit is reached is refused (not queued)
/// and says so on that device.
#[derive(Debug, Default)]
pub struct Pings {
    entries: HashMap<String, PingEntry>,
    next_ticket: u64,
}

/// Pings from the window running at the same time at most (the same
/// limit as the menu's idle checks, [`MAX_RUNNING_CHECKS`]).
pub const MAX_RUNNING_PINGS: usize = MAX_RUNNING_CHECKS;

/// What a refused click shows on its device.
pub fn too_many_pings() -> String {
    format!(
        "{MAX_RUNNING_PINGS} pings are already running in this window. Try again when one ends."
    )
}

#[derive(Debug, Clone)]
enum PingEntry {
    /// Started then with this ticket, not reported yet.
    Running { ticket: u64, started: Instant },
    /// Rayfish's report, or why there is none (cleaned).
    Done(Result<PingReport, String>),
    /// The last click was refused: [`MAX_RUNNING_PINGS`] were running.
    Refused,
}

impl PingEntry {
    /// Holds a slot: started, not reported, and not past [`ping_limit`]
    /// plus [`PING_GRACE`] (a lost ping frees its slot then).
    fn running(&self, now: Instant) -> bool {
        match self {
            PingEntry::Running { started, .. } => {
                now.saturating_duration_since(*started) < ping_limit() + PING_GRACE
            }
            PingEntry::Done(_) | PingEntry::Refused => false,
        }
    }
}

/// The ticket of a started Ping; [`Pings::finish`] takes it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingTicket(u64);

/// Why [`Pings::start`] started nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PingRefused {
    /// This device's ping runs (a double click): nothing changes.
    AlreadyRunning,
    /// [`MAX_RUNNING_PINGS`] run: the device shows [`too_many_pings`].
    TooMany,
}

impl Pings {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a Ping of `id` at `now`. The device's earlier result is
    /// dropped; a refusal for the limit replaces it with
    /// [`too_many_pings`].
    pub fn start(&mut self, id: &str, now: Instant) -> Result<PingTicket, PingRefused> {
        if self.entries.get(id).is_some_and(|e| e.running(now)) {
            return Err(PingRefused::AlreadyRunning);
        }
        if self.running(now) >= MAX_RUNNING_PINGS {
            self.entries.insert(id.to_owned(), PingEntry::Refused);
            return Err(PingRefused::TooMany);
        }
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        self.entries.insert(
            id.to_owned(),
            PingEntry::Running {
                ticket,
                started: now,
            },
        );
        Ok(PingTicket(ticket))
    }

    /// Pings running at `now`.
    pub fn running(&self, now: Instant) -> usize {
        self.entries.values().filter(|e| e.running(now)).count()
    }

    /// The Ping `ticket` of `id` ended with `result` (an error text is
    /// cleaned here). A report for a Ping that is no longer the device's
    /// latest (or was forgotten) is dropped.
    pub fn finish(&mut self, id: &str, ticket: PingTicket, result: Result<PingReport, String>) {
        if let Some(e) = self.entries.get_mut(id)
            && matches!(e, PingEntry::Running { ticket: t, .. } if *t == ticket.0)
        {
            *e = PingEntry::Done(result.map_err(|m| clean_capped(&m, MAX_ERROR_CHARS)));
        }
    }

    /// Keep only what the window can still show: entries of devices in
    /// the reading `o` (none without a reading), and running pings, which
    /// still hold their slot until they end.
    pub fn prune(&mut self, o: Option<&Overview>, now: Instant) {
        self.entries.retain(|id, e| {
            e.running(now) || o.is_some_and(|o| o.machines.iter().any(|m| &m.endpoint_id == id))
        });
    }

    /// The window closed: forget every result. Running pings stay (at most
    /// [`MAX_RUNNING_PINGS`]): they hold their slot until they end, so a
    /// reopened window cannot start more than the limit.
    pub fn window_closed(&mut self, now: Instant) {
        self.entries.retain(|_, e| e.running(now));
    }

    /// The Ping section of `id` at `now`.
    pub fn view(&self, id: &str, now: Instant) -> PingView {
        let failed = |result: String| PingView {
            running: false,
            button: "Ping".to_owned(),
            result: Some(result),
            failed: true,
            details: None,
        };
        match self.entries.get(id) {
            None => PingView {
                running: false,
                button: "Ping".to_owned(),
                result: None,
                failed: false,
                details: None,
            },
            Some(e @ PingEntry::Running { .. }) if e.running(now) => PingView {
                running: true,
                button: "Pinging…".to_owned(),
                result: None,
                failed: false,
                details: None,
            },
            Some(PingEntry::Running { .. }) => {
                failed("The last ping did not report back.".to_owned())
            }
            Some(PingEntry::Refused) => failed(too_many_pings()),
            Some(PingEntry::Done(Err(msg))) => failed(format!("The ping did not finish: {msg}")),
            Some(PingEntry::Done(Ok(report))) => report_view(report),
        }
    }
}

/// What the window shows for Rayfish's report: one result (the average
/// round trip, and the lost probes when any), and behind "Ping details" each
/// probe, the summary and the link Rayfish says the probes used.
fn report_view(r: &PingReport) -> PingView {
    let time = |ms: f64| rtt_text(ms).unwrap_or_else(|| "time not readable".to_owned());
    let lines = r
        .probes
        .iter()
        .enumerate()
        .map(|(i, p)| match p {
            Some(ms) => format!("Probe {}: {}", i + 1, time(*ms)),
            None => format!("Probe {}: no reply", i + 1),
        })
        .collect();
    let bars = r
        .probes
        .iter()
        .map(|p| p.filter(|ms| rtt_text(*ms).is_some()))
        .collect();
    let sent = r.sent();
    let received = r.received();
    let lost = sent - received;
    let (result, failed) = if sent == 0 {
        ("Rayfish sent no probes.".to_owned(), true)
    } else if received == 0 {
        ("No reply".to_owned(), true)
    } else {
        let avg = r
            .rtt_stats()
            .and_then(|(_, avg, _)| rtt_text(avg))
            .unwrap_or_else(|| format!("{received} of {sent} answered"));
        if lost > 0 {
            (format!("{avg} · {lost} of {sent} lost"), false)
        } else {
            (avg, false)
        }
    };
    let summary = if sent == 0 {
        "Rayfish sent no probes.".to_owned()
    } else if received == 0 {
        format!("No reply to any of the {sent} probes.")
    } else {
        let stats = r
            .rtt_stats()
            .map(|(min, avg, max)| {
                format!(
                    "; round trip min {}, avg {}, max {}",
                    time(min),
                    time(avg),
                    time(max)
                )
            })
            .unwrap_or_default();
        format!(
            "{received} of {sent} probes answered ({}% lost){stats}.",
            r.loss_percent()
        )
    };
    let network = clean_name(&r.network);
    let via = if network.is_empty() {
        conn_label(Some(r.conn)).to_owned()
    } else {
        format!("{} on {network}", conn_label(Some(r.conn)))
    };
    PingView {
        running: false,
        button: "Ping".to_owned(),
        result: Some(result),
        failed,
        details: (sent > 0).then_some(PingDetails {
            summary,
            via: Some(via),
            lines,
            bars,
        }),
    }
}

/// The text shown when the Rayfish request did not end within
/// [`ping_limit`] (nest-app's own deadline on top of the client's).
pub fn ping_timed_out() -> String {
    format!("Rayfish did not answer within {} s", limit_secs())
}

/// [`ping_limit`] in whole seconds, rounded up.
fn limit_secs() -> u128 {
    ping_limit().as_millis().div_ceil(1000)
}

/// A Rayfish error as one clean line (for [`Pings::finish`]).
pub fn ping_error(e: &nest_core::NestError) -> String {
    clean_message(&e.to_string())
}

#[cfg(test)]
mod tests;
