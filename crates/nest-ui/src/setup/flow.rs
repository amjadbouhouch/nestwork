//! The flow of the Setup window and of the main window's Add a device page
//! when this computer is on no network (S-M6; the Join window until M-R4):
//! one step machine, decided here and table-tested; `nest-app` only runs the
//! steps it asks for and shows the [`View`] it returns.
//!
//! ```text
//! detect ─┬─ Install / Update / Start / Grant (admin prompt, on a click only)
//!         ├─ Rayfish.app manages it ("Open Rayfish" only)
//!         ├─ blocked (too new, untrusted socket, …: "Check again" only)
//!         └─ ready ─ network (Create "home" | Join with a code)
//!                       └─ engine agent installed ─ done
//! ```
//!
//! - Each step's input is the last [`SetupState`] (S-M3's one detection) and
//!   what the user did; [`Flow::view`] is the next screen.
//! - The admin prompt never runs by itself: [`Flow::privileged_mode`] says
//!   which mode a click on the screen's button may run, and nothing while a
//!   step runs or after a timeout ("Check again" re-detects; it never
//!   prompts).
//! - Invite codes are hostile input: [`code_from_input`] caps the length,
//!   removes whitespace and decodes locally ([`InviteCode::parse`]) before
//!   anything is sent; its errors are fixed texts that never quote the code.
//!   [`join`] logs and returns nothing that holds the code.
//! - A network the flow creates or joins is opened to its machines right
//!   after (plan-lan-access §2.3, `open_after`): with the same `RayAdmin`,
//!   so no new admin prompt, and never over a deny rule. Whatever the open
//!   does, the network step counts as done; the done screen says what
//!   happened ([`OpenStep`]). A queued join opens nothing.

use nest_core::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::model::{clean_message, clean_name, is_unsafe_char};
use nest_core::ray::mutate::{
    InviteCode, JoinOptions, JoinOutcome, OpenOutcome, RESERVED_NETWORK_NAME, RayAdmin, SocketOwner,
};
use nest_core::services::{Access, is_open_rule};
use serde::Serialize;

use crate::install::{InstallError, Mode, RAYFISH_VERSION};
use crate::setup::{ProbePaths, RayProbe, Refusal, SetupState, probe_error};
use crate::view::OpenKind;

/// The network name the Create step suggests.
pub const DEFAULT_NETWORK_NAME: &str = "home";

/// Longest invite code input the window may send, in bytes, before
/// whitespace is removed. A code is at most 120 characters
/// (`ray_proto::invite::MAX_CODE_LEN`); this leaves room for a code pasted
/// with spaces or line breaks, and stops anything larger before it is
/// looked at.
pub const MAX_CODE_INPUT: usize = 1024;

/// Longest network name input the window may send, in bytes. Rayfish takes
/// at most 63 (`check_ray_label` says so in a clear message); anything past
/// this cap is refused before any check.
pub const MAX_NAME_INPUT: usize = 256;

// ---------------------------------------------------------------------------
// Windows

/// Which window a flow belongs to. Each has a fixed label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Entry {
    /// First run and the menu's "Set up / Start / Update Rayfish…" rows: the
    /// network step is skipped when this Mac is on a network already.
    Setup,
    /// The main window's Add a device page when this computer is on no
    /// network ("Join a network…" in the menu opens it, M-R4): the network
    /// step opens on Join. The flow lives while the page is shown.
    AddDevice,
}

impl Entry {
    pub const ALL: [Entry; 2] = [Entry::Setup, Entry::AddDevice];

    /// The window label.
    pub fn label(self) -> &'static str {
        match self {
            Entry::Setup => "setup",
            Entry::AddDevice => crate::view::main_window::WINDOW_LABEL,
        }
    }

    /// The flow a window label may use; `None` for every other window.
    pub fn of_label(label: &str) -> Option<Entry> {
        Entry::ALL.into_iter().find(|e| e.label() == label)
    }

    /// The window title (fixed text: never anything the user typed). The
    /// Add a device page does not show it (it has its own heading).
    pub fn title(self) -> &'static str {
        match self {
            Entry::Setup => "Set up Nestwork",
            Entry::AddDevice => "Join a network",
        }
    }
}

/// What a menu row of the setup family does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    /// Open (or focus) this window; it detects and shows the right step.
    Window(Entry),
    /// Open Rayfish.app; no window.
    OpenRayfishApp,
    /// Restart the engine LaunchAgent; no window, the menu shows the result.
    RestartEngine,
    /// Not a setup row (the main window, Approvals: other windows).
    Other,
}

/// The target of a menu row.
pub fn menu_target(kind: OpenKind) -> MenuTarget {
    match kind {
        OpenKind::SetupRayfish | OpenKind::StartRayfish | OpenKind::UpdateRayfish => {
            MenuTarget::Window(Entry::Setup)
        }
        OpenKind::OpenRayfishApp => MenuTarget::OpenRayfishApp,
        OpenKind::RestartEngine => MenuTarget::RestartEngine,
        // "Join a network…" opens the main window's Add a device page (M-R4).
        OpenKind::Main
        | OpenKind::Approvals
        | OpenKind::AddDevice
        | OpenKind::JoinNetwork
        | OpenKind::Files => MenuTarget::Other,
    }
}

// ---------------------------------------------------------------------------
// Inputs from the page

/// A string argument from the webview: at most `max` bytes and no control or
/// invisible format characters. The message names the field, never the value.
pub fn check_text_arg(what: &str, value: &str, max: usize) -> Result<(), String> {
    if value.len() > max {
        return Err(format!("The {what} is too long."));
    }
    if value.chars().any(|c| c.is_control() || is_unsafe_char(c)) {
        return Err(format!("The {what} contains control characters."));
    }
    Ok(())
}

/// The invite code the user pasted: length cap on the raw input, then every
/// whitespace character (spaces, line breaks; a base58 code has none) is
/// removed, then the code is decoded locally ([`InviteCode::parse`] also
/// ignores a byte order mark around the code). Errors are fixed texts
/// ([`NestError::InvalidInvite`]) that never contain any part of `raw`.
pub fn code_from_input(raw: &str) -> Result<InviteCode, NestError> {
    if raw.len() > MAX_CODE_INPUT {
        return Err(NestError::InvalidInvite {
            reason: "too long (an invite code has at most 120 characters)",
        });
    }
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    InviteCode::parse(&compact)
}

/// Where the probes look for the app: the system paths, with the socket the
/// app's `RayAdmin` uses, and the socket owners its own check accepts (root;
/// also `own_uid` under the debug-build test hook,
/// `SocketOwner::CurrentUser`). Menu and windows use the same, so they never
/// disagree about a socket.
pub fn probe_paths(socket: &std::path::Path, owner: SocketOwner, own_uid: u32) -> ProbePaths {
    let mut paths = ProbePaths::system();
    paths.socket = socket.to_owned();
    if owner == SocketOwner::CurrentUser {
        paths.trusted_uids.push(own_uid);
    }
    paths
}

// ---------------------------------------------------------------------------
// Rayfish calls

/// What one `Status` read says, for the flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub probe: RayProbe,
    /// This Mac is on a network, or has asked to join one.
    pub on_network: bool,
}

/// Read Rayfish once (`Status`, an open read; the client's timeout).
pub async fn read(client: &RayClient) -> Reading {
    match client.status().await {
        Ok(s) => Reading {
            probe: RayProbe::Running {
                version: nest_core::ray::model::clean_text_max(&s.daemon_version, 64),
                active: s.active,
                auto_update: s.auto_update,
            },
            on_network: !s.networks.is_empty() || !s.pending_networks.is_empty(),
        },
        Err(e) => Reading {
            probe: probe_error(&e),
            on_network: false,
        },
    }
}

/// A network step that worked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkDone {
    Created {
        name: String,
        my_ipv6: String,
        opened: OpenStep,
    },
    Joined {
        network: String,
        my_ipv6: String,
        opened: OpenStep,
    },
    /// Queued for a coordinator's approval. Nothing was opened: the network
    /// has no name here yet.
    Queued,
}

/// What opening the network did after Create or Join (`open_after`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenStep {
    /// The open rule was added.
    /// - `was_open`: something else already let the network's machines in
    ///   (`OpenOutcome::Opened.was_open`, e.g. default allow); the rule now
    ///   keeps it open if that changes.
    /// - `replaced_suggestion`: Rayfish deleted the network's own suggested
    ///   rule of the same shape to add this one (`replaced` holds a rule with
    ///   `suggested_by`); it is gone until the network sends it again.
    Opened {
        was_open: bool,
        replaced_suggestion: bool,
    },
    /// `open_network` found the network open already and sent nothing.
    /// `closable`: what opens it is a local open rule of exactly the shape
    /// `nestwork close` removes ([`is_open_rule`]); else it is some other
    /// Rayfish firewall setting. Which settings `open_network` counts as
    /// already open is its own choice; this only reads the `Access` it
    /// returns.
    AlreadyOpen { closable: bool },
    /// Inbound deny rules would be overridden; nothing was sent (the app
    /// never overrides one). `denies`: how many.
    Blocked { denies: usize },
    /// The open failed (timeout, no rights, …): one clean line, never quoting
    /// anything but Rayfish's cleaned text.
    Failed(String),
}

/// A network step that did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    /// Rayfish refused for a reason setup can fix (not operator, app mode).
    Refused(Refusal),
    /// One clean line for the window.
    Failed(String),
}

impl StepError {
    fn of(err: &NestError) -> Self {
        match Refusal::of(err) {
            Some(r) => StepError::Refused(r),
            None => StepError::Failed(clean_message(&err.to_string())),
        }
    }
}

/// Create the network `name` (closed, this Mac coordinates it), then open
/// it (`open_after`). The name is checked by `create_network` (Rayfish's
/// label rule, `any` reserved) before anything is sent.
pub async fn create(admin: &RayAdmin, name: &str) -> Result<NetworkDone, StepError> {
    match admin.create_network(name, None).await {
        Ok(c) => {
            let opened = open_after(admin, &c.name).await;
            Ok(NetworkDone::Created {
                name: c.name,
                my_ipv6: c.my_ipv6,
                opened,
            })
        }
        Err(e) => {
            let mut err = StepError::of(&e);
            // The shared refusal of `any` ends "Nothing was changed."; on
            // this screen the user picks the name, so say what to do.
            if name == RESERVED_NETWORK_NAME
                && let StepError::Failed(msg) = &mut err
            {
                msg.push_str(" Choose another name.");
            }
            Err(err)
        }
    }
}

/// Join with the code the user pasted, then open the network once joined
/// (`open_after`; a queued join opens nothing). Decoded locally first
/// ([`code_from_input`]): a bad code sends nothing. The raw text is not kept
/// past the decode; only the code's length is logged (by `RayAdmin::join`).
pub async fn join(admin: &RayAdmin, raw: &str) -> Result<NetworkDone, StepError> {
    let code = code_from_input(raw).map_err(|e| StepError::of(&e))?;
    match admin.join(&code, JoinOptions::default()).await {
        Ok(JoinOutcome::Joined { network, my_ipv6 }) => {
            let opened = open_after(admin, &network).await;
            Ok(NetworkDone::Joined {
                network,
                my_ipv6,
                opened,
            })
        }
        Ok(JoinOutcome::Queued { .. }) => Ok(NetworkDone::Queued),
        Err(e) => Err(StepError::of(&e)),
    }
}

/// Open `network` to its machines after the flow created or joined it
/// (`RayAdmin::open_network`, never `override_deny`), with the `admin` the
/// step used: the same rights, no new admin prompt. Never fails the step:
/// every outcome is an [`OpenStep`] for the done screen.
async fn open_after(admin: &RayAdmin, network: &str) -> OpenStep {
    match admin.open_network(network, false).await {
        Ok(OpenOutcome::Opened {
            replaced, was_open, ..
        }) => OpenStep::Opened {
            was_open: was_open.is_some(),
            replaced_suggestion: replaced.iter().any(|r| r.suggested_by.is_some()),
        },
        Ok(OpenOutcome::AlreadyOpen(access)) => OpenStep::AlreadyOpen {
            closable: matches!(&access, Access::Open { rule } if is_open_rule(rule, network)),
        },
        Ok(OpenOutcome::BlockedByDeny(rules)) => OpenStep::Blocked {
            denies: rules.len(),
        },
        // Rayfish refused the `FirewallAdd` (not the operator, or in app
        // mode not the user who connected the app): plain words instead of
        // the CLI hint. Every other error keeps its own cleaned text.
        Err(NestError::RayPermission { .. }) => {
            OpenStep::Failed("Rayfish did not let your account change its firewall".to_owned())
        }
        Err(e) => OpenStep::Failed(clean_message(&e.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Flow

/// What runs right now (one step at a time per window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Checking,
    Rayfish(Mode),
    Creating,
    Joining,
    Engine,
    OpeningApp,
}

impl Busy {
    fn text(self) -> &'static str {
        match self {
            Busy::Checking => "Checking Rayfish…",
            Busy::Rayfish(_) => "Waiting for the administrator password…",
            Busy::Creating => "Creating the network…",
            Busy::Joining => "Joining… (this can take up to 30 seconds)",
            Busy::Engine => "Starting the Nestwork engine…",
            Busy::OpeningApp => "Opening Rayfish…",
        }
    }
}

/// The engine LaunchAgent step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStep {
    NotTried,
    Failed,
    Done,
}

/// Something the app must run next without a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// Install (or repair) the engine LaunchAgent (S-M4 `install_engine`).
    InstallEngine,
}

/// Which tab the network step opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pick {
    Create,
    Join,
}

/// One window's flow state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flow {
    entry: Entry,
    setup: Option<SetupState>,
    on_network: bool,
    refusal: Option<Refusal>,
    network: Option<NetworkDone>,
    engine: EngineStep,
    /// The last admin prompt timed out: only "Check again" until a new
    /// detection.
    timed_out: bool,
    busy: Option<Busy>,
    message: Option<Line>,
}

/// One line under the screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    pub error: bool,
    pub text: String,
}

impl Line {
    fn info(text: impl Into<String>) -> Self {
        Line {
            error: false,
            text: text.into(),
        }
    }

    fn error(text: impl AsRef<str>) -> Self {
        Line {
            error: true,
            text: clean_message(text.as_ref()),
        }
    }
}

/// What the window shows. Serialized for the page (`step` names the screen).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Screen {
    /// No detection yet.
    Checking,
    /// Rayfish needs an admin step. `button` is `None` after a timeout:
    /// only "Check again".
    Rayfish {
        mode: &'static str,
        title: &'static str,
        text: String,
        button: Option<&'static str>,
    },
    /// Rayfish.app runs the network: "Open Rayfish" only.
    RayfishApp {
        running: bool,
        text: &'static str,
    },
    /// Nothing setup can do; "Check again".
    Blocked {
        text: String,
    },
    /// Create a network or join one.
    Network {
        pick: Pick,
        default_name: &'static str,
    },
    /// The engine LaunchAgent is being installed, or failed ("Try again").
    Engine {
        failed: bool,
    },
    Done {
        text: String,
    },
}

/// The whole window state for the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct View {
    pub title: &'static str,
    pub screen: Screen,
    /// A step runs: buttons off, spinner with this text.
    pub busy: Option<&'static str>,
    pub message: Option<Line>,
    pub warning: Option<String>,
}

impl Flow {
    pub fn new(entry: Entry) -> Self {
        Flow {
            entry,
            setup: None,
            on_network: false,
            refusal: None,
            network: None,
            engine: EngineStep::NotTried,
            timed_out: false,
            busy: None,
            message: None,
        }
    }

    pub fn entry(&self) -> Entry {
        self.entry
    }

    /// The refusal to feed into the next detection (`setup::gather`).
    pub fn refusal(&self) -> Option<Refusal> {
        self.refusal
    }

    pub fn busy(&self) -> Option<Busy> {
        self.busy
    }

    /// Start a step; `false` (nothing changes) when one already runs.
    /// A step the user started clears the last message.
    pub fn begin(&mut self, busy: Busy) -> bool {
        if self.busy.is_some() {
            return false;
        }
        if busy != Busy::Engine {
            self.message = None;
        }
        self.busy = Some(busy);
        true
    }

    /// The running step ended.
    pub fn end(&mut self) {
        self.busy = None;
    }

    /// Show `text` as an error line (bad input caught before any call).
    pub fn fail(&mut self, text: &str) {
        self.message = Some(Line::error(text));
    }

    /// A detection result. Clears the timeout state: the screen offers the
    /// step's button again if one is still needed.
    pub fn detected(&mut self, state: SetupState, on_network: bool) {
        self.setup = Some(state);
        self.on_network = on_network;
        self.timed_out = false;
    }

    /// The admin mode a click on this screen's button may run: only on a
    /// Rayfish step, with no step running and no timeout pending.
    pub fn privileged_mode(&self) -> Option<Mode> {
        if self.busy.is_some() || self.timed_out {
            return None;
        }
        match self.screen() {
            Screen::Rayfish { .. } => self.setup.as_ref()?.action().mode(),
            _ => None,
        }
    }

    /// How an admin prompt ended. The caller detects again afterwards, except
    /// after a timeout (the script may still run; the user clicks "Check
    /// again").
    pub fn privileged_done(&mut self, mode: Mode, result: &Result<String, InstallError>) {
        match result {
            Ok(_) => {
                if mode == Mode::Grant {
                    self.refusal = None;
                }
                self.message = Some(Line::info(match mode {
                    Mode::Install => "Rayfish is installed.",
                    Mode::Update => "Rayfish is updated.",
                    Mode::Start => "Rayfish is started.",
                    Mode::Grant => "Your account may now change Rayfish settings.",
                }));
            }
            Err(e) => {
                if matches!(e, InstallError::Timeout { .. }) {
                    self.timed_out = true;
                }
                self.message = Some(Line::error(e.to_string()));
            }
        }
    }

    /// How Create or Join ended.
    pub fn network_done(&mut self, result: Result<NetworkDone, StepError>) {
        match result {
            Ok(done) => {
                self.network = Some(done);
                self.engine = EngineStep::NotTried;
            }
            Err(StepError::Refused(Refusal::NotOperator)) => {
                self.refusal = Some(Refusal::NotOperator);
                if let Some(SetupState::Ready { needs_operator, .. }) = &mut self.setup {
                    *needs_operator = true;
                }
                self.message = Some(Line::info(
                    "Rayfish did not let your account make this change. Grant access, then try again.",
                ));
            }
            Err(StepError::Refused(Refusal::ManagedByApp)) => {
                self.refusal = Some(Refusal::ManagedByApp);
                self.setup = Some(SetupState::AppMode { running: true });
            }
            Err(StepError::Failed(msg)) => self.message = Some(Line::error(msg)),
        }
    }

    /// How the engine LaunchAgent step ended (`Err`: one clean line).
    pub fn engine_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.engine = EngineStep::Done,
            Err(e) => {
                self.engine = EngineStep::Failed;
                self.message = Some(Line::error(format!(
                    "The Nestwork engine could not be started: {e}"
                )));
            }
        }
    }

    /// "Try again" on a failed engine step.
    pub fn retry_engine(&mut self) -> bool {
        if self.busy.is_some() || self.engine != EngineStep::Failed {
            return false;
        }
        self.engine = EngineStep::NotTried;
        true
    }

    /// The step to run now without a click, if any.
    pub fn next_task(&self) -> Option<Task> {
        let ready = self.busy.is_none() && self.engine == EngineStep::NotTried;
        (ready && matches!(self.screen(), Screen::Engine { .. })).then_some(Task::InstallEngine)
    }

    /// The window as the page shows it.
    pub fn view(&self) -> View {
        let warning = self
            .setup
            .as_ref()
            .filter(|s| s.auto_update() && !matches!(s, SetupState::AppMode { .. }))
            .map(|_| {
                format!(
                    "Rayfish updates itself automatically and may move past {RAYFISH_VERSION}, \
                     the version this Nestwork supports."
                )
            });
        View {
            title: self.entry.title(),
            screen: self.screen(),
            busy: self.busy.map(Busy::text),
            message: self.message.clone(),
            warning,
        }
    }

    /// The screen for the current state. Pure.
    pub fn screen(&self) -> Screen {
        let Some(state) = &self.setup else {
            return Screen::Checking;
        };
        if let SetupState::AppMode { running } = state {
            return Screen::RayfishApp {
                running: *running,
                text: if *running {
                    "The Rayfish app runs the network on this Mac. Use it to connect, create or \
                     join networks; Nestwork works with it."
                } else {
                    "The Rayfish app is installed but not connected. Open it and connect; \
                     Nestwork works with it."
                },
            };
        }
        if let Some(mode) = state.action().mode() {
            let (title, text, button) = rayfish_step(state, mode);
            return Screen::Rayfish {
                mode: mode.word(),
                title,
                text,
                button: (!self.timed_out).then_some(button),
            };
        }
        let SetupState::Ready { active, .. } = state else {
            return Screen::Blocked {
                text: blocked_text(state),
            };
        };
        let need_network =
            self.network.is_none() && (self.entry == Entry::AddDevice || !self.on_network);
        if need_network {
            return Screen::Network {
                pick: match self.entry {
                    Entry::Setup => Pick::Create,
                    Entry::AddDevice => Pick::Join,
                },
                default_name: DEFAULT_NETWORK_NAME,
            };
        }
        match self.engine {
            EngineStep::NotTried => Screen::Engine { failed: false },
            EngineStep::Failed => Screen::Engine { failed: true },
            EngineStep::Done => Screen::Done {
                text: done_text(self.network.as_ref(), *active),
            },
        }
    }
}

/// Title, text and button of a Rayfish admin step.
fn rayfish_step(state: &SetupState, mode: Mode) -> (&'static str, String, &'static str) {
    let password = "macOS asks for an administrator password.";
    match (state, mode) {
        (SetupState::Stopped { safe: false }, _) => (
            "Reinstall Rayfish",
            format!(
                "The installed Rayfish service is not owned by root or can be changed by other \
                 users, so Nestwork will not start it. Reinstalling puts Rayfish \
                 {RAYFISH_VERSION} in a safe place; {password}"
            ),
            "Reinstall Rayfish…",
        ),
        (_, Mode::Install) => (
            "Install Rayfish",
            format!(
                "Nestwork runs on Rayfish {RAYFISH_VERSION}, a private network service. \
                 Nestwork downloads it, checks it against a fixed fingerprint and installs it; \
                 {password}"
            ),
            "Install Rayfish…",
        ),
        (_, Mode::Update) => {
            let found = match state {
                SetupState::Outdated { version, .. } if !version.is_empty() => {
                    format!("Rayfish {} is installed", clean_name(version))
                }
                _ => "An older Rayfish is installed".to_owned(),
            };
            (
                "Update Rayfish",
                format!("{found}; this Nestwork needs {RAYFISH_VERSION}. {password}"),
                "Update Rayfish…",
            )
        }
        (_, Mode::Start) => (
            "Start Rayfish",
            format!("Rayfish is installed but not running. {password}"),
            "Start Rayfish…",
        ),
        (_, Mode::Grant) => (
            "Allow access",
            format!(
                "Rayfish must let your account make changes, such as creating or joining a \
                 network. {password}"
            ),
            "Grant access…",
        ),
    }
}

fn blocked_text(state: &SetupState) -> String {
    match state {
        SetupState::TooNew { version, .. } => format!(
            "Rayfish {} is newer than this Nestwork supports ({RAYFISH_VERSION}). Update \
             Nestwork; Rayfish is never downgraded.",
            clean_name(version)
        ),
        SetupState::UnknownVersion { version, .. } => format!(
            "Rayfish reports the version \u{201C}{}\u{201D}, which Nestwork cannot read. Nothing \
             was changed.",
            clean_name(version)
        ),
        SetupState::UntrustedSocket => "The Rayfish socket is not owned by root, so Nestwork \
             sends it nothing. Check your Rayfish install."
            .to_owned(),
        SetupState::Unreachable(why) => {
            format!("Rayfish does not answer: {}", clean_message(why))
        }
        SetupState::Unsupported => "This Mac's processor is not supported by Rayfish.".to_owned(),
        // Not blocked states; listed for completeness.
        SetupState::NotInstalled
        | SetupState::Ready { .. }
        | SetupState::Outdated { .. }
        | SetupState::Stopped { .. }
        | SetupState::AppMode { .. } => "Check Rayfish again.".to_owned(),
    }
}

fn done_text(network: Option<&NetworkDone>, active: bool) -> String {
    let mut text = match network {
        Some(NetworkDone::Created {
            name,
            my_ipv6,
            opened,
        }) => format!(
            "Created the network \u{201C}{}\u{201D}; this Mac ({}) coordinates it. Add devices \
             with \u{201C}Add a device…\u{201D} in the menu. {}",
            label(name),
            label(my_ipv6),
            open_text(name, opened, Who::Coordinator)
        ),
        Some(NetworkDone::Joined {
            network,
            my_ipv6,
            opened,
        }) => format!(
            "Joined \u{201C}{}\u{201D}. This Mac's address there is {}. {}",
            label(network),
            label(my_ipv6),
            open_text(network, opened, Who::Member)
        ),
        Some(NetworkDone::Queued) => "Waiting for a coordinator to admit this Mac. The menu \
             shows the network once it does. It does not open by itself: once this Mac is in, \
             run `nestwork open <network>` to let the machines on it reach the services on \
             this Mac."
            .to_owned(),
        None => "Nestwork is set up and running.".to_owned(),
    };
    if !active {
        text.push_str(" Rayfish is on standby: turn on \u{201C}Connected\u{201D} in the menu.");
    }
    text
}

/// Text from Rayfish or another machine (a name, an address, a reason) for
/// the done screen: cleaned ([`clean_message`]: no control or invisible
/// characters, capped), and a backtick shown as `'`, so it can never open or
/// close what looks like a command.
fn shown(s: &str) -> String {
    clean_message(s).replace('`', "'")
}

/// A name or address: [`shown`], capped like [`clean_name`].
fn label(s: &str) -> String {
    clean_name(s).replace('`', "'")
}

/// Whose network it is, for who decides who may join it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    /// This Mac created it: `create_network` makes it `Restricted`. Rayfish
    /// then admits a machine with an invite (rf:src/daemon/mesh/accept.rs:514-518)
    /// or an approval (:500-512, queued at :545), and with neither a device
    /// of this Mac's owner (`owner_admits`, :95-100) or of a user already on
    /// the network (`member_admits`, :102-115; both used at :528-541).
    Coordinator,
    /// This Mac joined it: its coordinator decides.
    Member,
}

/// What opening `network` did, for the done screen: the warning
/// (plan-lan-access §2.6) when it is open, else why not and the command.
/// The name is a quoted label only, never inside a command.
fn open_text(network: &str, opened: &OpenStep, who: Who) -> String {
    let net = format!("\u{201C}{}\u{201D}", label(network));
    match opened {
        OpenStep::Opened {
            was_open,
            replaced_suggestion,
        } => {
            let mut before = String::new();
            if *replaced_suggestion {
                before.push_str(&format!(
                    "{net} was already open by a rule the network suggested; Nestwork's own \
                     rule took its place. "
                ));
            }
            if *was_open {
                before.push_str(&format!(
                    "{net} was already open through other Rayfish firewall settings; Nestwork \
                     added its own rule, so it stays open if they change. "
                ));
            }
            let reach = if before.is_empty() {
                "can now reach"
            } else {
                "can reach"
            };
            format!(
                "{before}{} To close it again, run `nestwork close <network>` (network {net}); \
                 it also says if anything else still lets machines in.",
                warning(&net, reach, who)
            )
        }
        OpenStep::AlreadyOpen { closable: true } => format!(
            "{net} was already open: a firewall rule from before lets its machines in, so \
             nothing was changed. {} `nestwork close <network>` removes that rule (network \
             {net}).",
            warning(&net, "can reach", who)
        ),
        OpenStep::AlreadyOpen { closable: false } => format!(
            "{net} was already open: other Rayfish firewall settings let its machines in, so \
             nothing was changed. {} `ray firewall show` lists those settings.",
            warning(&net, "can reach", who)
        ),
        OpenStep::Blocked { denies } => {
            let (rules, apply, them) = if *denies == 1 {
                ("a deny rule".to_owned(), "applies", "it")
            } else {
                (format!("{denies} deny rules"), "apply", "them")
            };
            format!(
                "Your network works, but it was not opened: {rules} in this Mac's Rayfish \
                 firewall {apply} to some machines on {net}, and opening would override {them}, \
                 so nothing was changed. `ray firewall show` lists the rules. To open it \
                 anyway, run `nestwork open <network> --override-deny` (network {net})."
            )
        }
        OpenStep::Failed(why) => format!(
            "Your network works, but opening it failed: {}. Other machines may not reach the \
             services on this Mac yet. Try again with `nestwork open <network>` (network {net}).",
            shown(why.trim_end_matches('.'))
        ),
    }
}

/// The warning (plan-lan-access §2.6) for an open network; `net` is the
/// quoted label, `reach` "can now reach" or "can reach".
fn warning(net: &str, reach: &str, who: Who) -> String {
    let join = match who {
        Who::Coordinator => format!(
            "Machines join {net} with an invite or your approval, and so can the other devices \
             of anyone already on it."
        ),
        Who::Member => format!("Who can join {net} is up to its coordinator."),
    };
    format!(
        "Machines on {net} {reach} every service on this Mac that listens on the network, as \
         on a home Wi-Fi: web servers, file shares, game servers, SSH. Machines that join {net} \
         later can too. Services that listen only on 127.0.0.1 (localhost) stay private. {join}"
    )
}

// Unix only until the Windows app slices (plan-xplat X-WA*): these tests use
// the fake Rayfish daemon (a Unix socket) or macOS paths and tools.
#[cfg(all(test, unix))]
mod tests;
