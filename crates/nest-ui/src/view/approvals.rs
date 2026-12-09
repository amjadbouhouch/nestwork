//! Approvals window (S-M8): two lists, and the Approve / Deny calls behind
//! the window's buttons.
//!
//! - **Rayfish join requests**, per network this Mac coordinates
//!   (`RayAdmin::requests` / `accept_request` / `deny_request`). Rayfish lists
//!   a request by its short id only (`fmt_short()`, 10 hex characters,
//!   rf:src/daemon/mesh/invite.rs:280; iroh-base-1.6.0 src/key.rs:142-148,
//!   181-182); the joiner's full endpoint id never reaches a client, so the
//!   short id is the most exact selector there is. An action sends exactly
//!   that id, never the claimed hostname.
//! - **Nestwork engines** waiting for approval (`ControlClient::pending` /
//!   `approve` / `deny`), by **full** fingerprint only.
//!
//! Each row shows the peer's name as "claims to be “…”" (after `clean_name`;
//! anyone can claim any name) next to its ids, so two requests with the same
//! claimed name are told apart by id. A menu click only opens the window; a
//! row's Approve / Deny asks for confirmation in the page first, and one
//! action runs at a time per window ([`Approvals`] holds an [`InFlight`]
//! slot), so a double click makes one call.
//!
//! Lists go stale (another coordinator, the CLI): an action re-checks the
//! request first, and when it is gone answers [`OutcomeKind::Handled`]
//! ("already handled") without sending anything; the page then reloads.
//! Each list fails on its own: the engine down leaves the Rayfish list
//! working, and the reverse.

use std::time::{SystemTime, UNIX_EPOCH};

use nest_core::NestError;
use nest_core::control::client::ControlClient;
use nest_core::engine::{EngineEntry, EntryState};
use nest_core::identity::{FINGERPRINT_CHARS, FINGERPRINT_PREFIX};
use nest_core::ray::model::{clean_message, clean_name, is_unsafe_char};
use nest_core::ray::mutate::{JoinRequest, RayAdmin};
use serde::Serialize;

use super::InFlight;

/// Rows shown per list (per network for join requests). The engine keeps
/// at most this many pending engines (`nest_core::approvals::PENDING_CAP`,
/// approvals.rs:52), so its list is never cut; Rayfish queues up to 256 join
/// requests per network (`MAX_PENDING_JOINS`, rf:src/daemon/mesh/accept.rs:74),
/// and the rest of those is counted in a "more" line.
pub const MAX_ROWS: usize = nest_core::approvals::PENDING_CAP;

/// Coordinated networks listed at most; each costs two Rayfish reads.
pub const MAX_NETWORKS: usize = 16;

/// Length of a Rayfish short id: hex of the first 5 bytes of the endpoint
/// id (iroh-base-1.6.0 src/key.rs:142-148, 181-182).
pub const SHORT_ID_LEN: usize = 10;

/// Longest network name accepted from the page, in bytes. Names come from
/// our own `Status` read; this only bounds what the webview can send.
pub const MAX_NETWORK_ARG_BYTES: usize = 256;

/// Full fingerprint length: `nest:` + 5 groups of 4 + 4 dashes.
pub const FINGERPRINT_LEN: usize = FINGERPRINT_PREFIX.len() + FINGERPRINT_CHARS + 4;

/// Characters of a fingerprint's short form after `nest:` (two groups, the
/// CLI's shortest accepted prefix).
const SHORT_FINGERPRINT_CHARS: usize = 9;

// ---------------------------------------------------------------------------
// Page model (sent to the webview as JSON; every text is already one safe
// line, and the page inserts it with `textContent`)
// ---------------------------------------------------------------------------

/// Everything the Approvals window shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalsPage {
    pub rayfish: RayList,
    pub engine: EngineList,
}

/// Rayfish join requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RayList {
    /// Why there is nothing to list: Rayfish not running, its error, or no
    /// network coordinated here. `None` when `networks` is the answer.
    pub message: Option<String>,
    pub networks: Vec<NetworkRequests>,
    /// "N more networks …" when more than [`MAX_NETWORKS`] are coordinated.
    pub more: Option<String>,
}

/// The join requests of one coordinated network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkRequests {
    /// Heading, e.g. `Network “home”`.
    pub title: String,
    /// The network name to send back with an action (as Rayfish's `Status`
    /// read gave it, cleaned).
    pub network: String,
    /// This network's requests could not be read (cleaned, one line).
    pub error: Option<String>,
    /// "No join requests." when the list is empty and there is no error.
    pub empty: Option<String>,
    pub rows: Vec<RequestRow>,
    /// "N more not shown …" past [`MAX_ROWS`].
    pub more: Option<String>,
}

/// One Rayfish join request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestRow {
    /// The short id: shown, and sent back as the selector.
    pub id: String,
    /// `claims to be “desktop”` or `gave no name`.
    pub claims: String,
    /// `waiting 3 min`.
    pub seen: String,
    pub confirm_approve: String,
    pub confirm_deny: String,
}

/// Nestwork engines waiting for approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineList {
    /// "Nestwork engine is not running", another error, or "No engines
    /// waiting." `None` when `rows` is the answer.
    pub message: Option<String>,
    pub rows: Vec<EngineRow>,
    pub more: Option<String>,
}

/// One engine waiting for approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineRow {
    /// Full fingerprint: shown (selectable), and sent back as the selector.
    pub fingerprint: String,
    /// `nest:ABCD-EFGH`, for headings and confirmations.
    pub short: String,
    /// `claims to be “laptop”` or `gave no name`.
    pub claims: String,
    /// `claims Rayfish id 1a2b3c4d5e`, or empty.
    pub endpoint: String,
    /// `first seen 3 min ago`.
    pub seen: String,
    pub confirm_approve: String,
    pub confirm_deny: String,
}

/// How an Approve / Deny ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutcomeKind {
    /// The call went through.
    Done,
    /// The request was gone already (another coordinator, the CLI); nothing
    /// was sent. The page reloads.
    Handled,
    /// Another action of this window is still running; nothing was sent.
    Busy,
    /// Refused here (bad argument) or by Rayfish / the engine.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub kind: OutcomeKind,
    /// One clean line for the page.
    pub message: String,
}

impl Outcome {
    fn new(kind: OutcomeKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self::new(OutcomeKind::Failed, message)
    }

    fn busy() -> Self {
        Self::new(
            OutcomeKind::Busy,
            "Another approval is still running; try again when it is done.",
        )
    }
}

// ---------------------------------------------------------------------------
// Argument checks (the webview sends these back; checked before any call)
// ---------------------------------------------------------------------------

/// A Rayfish short id exactly as listed: [`SHORT_ID_LEN`] lowercase hex.
pub fn check_short_id(id: &str) -> Result<(), String> {
    let ok = id.len() == SHORT_ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    ok.then_some(())
        .ok_or_else(|| "Not a request id from this window; nothing was sent.".to_owned())
}

/// A full fingerprint exactly as the engine prints it:
/// `nest:XXXX-XXXX-XXXX-XXXX-XXXX`, base32 upper case (RFC 4648: A–Z, 2–7).
pub fn check_fingerprint(fp: &str) -> Result<(), String> {
    let bad = || "Not a full engine fingerprint; nothing was sent.".to_owned();
    let rest = fp.strip_prefix(FINGERPRINT_PREFIX).ok_or_else(bad)?;
    if fp.len() != FINGERPRINT_LEN {
        return Err(bad());
    }
    let groups: Vec<&str> = rest.split('-').collect();
    let ok = groups.len() == FINGERPRINT_CHARS / 4
        && groups
            .iter()
            .all(|g| g.len() == 4 && g.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7')));
    ok.then_some(()).ok_or_else(bad)
}

/// A network name from this window: non-empty, at most
/// [`MAX_NETWORK_ARG_BYTES`], no control or invisible characters, no
/// surrounding spaces, not `*`.
pub fn check_network(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NETWORK_ARG_BYTES
        && name != "*"
        && name.trim() == name
        && !name.chars().any(is_unsafe_char);
    ok.then_some(())
        .ok_or_else(|| "Not a network from this window; nothing was sent.".to_owned())
}

// ---------------------------------------------------------------------------
// Building the lists (pure)
// ---------------------------------------------------------------------------

/// `claims to be “x”` (cleaned, bounded) or `gave no name`.
fn claims(name: Option<&str>) -> String {
    match name.map(clean_name).filter(|n| !n.trim().is_empty()) {
        Some(n) => format!("claims to be “{n}”"),
        None => "gave no name".to_owned(),
    }
}

/// `42 s`, `3 min`, `2 h`, `5 d` (rounded down).
pub fn duration_text(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86_400 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86_400),
    }
}

/// The Rayfish list when it could not be read at all.
pub fn ray_list_error(e: &NestError) -> RayList {
    RayList {
        message: Some(ray_error(e)),
        networks: Vec::new(),
        more: None,
    }
}

/// The Rayfish list from the names of the networks this Mac coordinates
/// (already cut to [`MAX_NETWORKS`]), each with its `Requests` result, and
/// how many coordinated networks were left out.
pub fn ray_list(
    networks: Vec<(String, nest_core::Result<Vec<JoinRequest>>)>,
    hidden: usize,
    platform: super::Platform,
) -> RayList {
    if networks.is_empty() {
        return RayList {
            message: Some(format!(
                "{} coordinates no network, so no join requests come here.",
                platform.this_device()
            )),
            networks: Vec::new(),
            more: None,
        };
    }
    RayList {
        message: None,
        networks: networks
            .into_iter()
            .map(|(name, result)| network_requests(&name, result))
            .collect(),
        more: (hidden > 0).then(|| {
            format!(
                "{hidden} more coordinated networks not shown; use `nestwork requests <network>`."
            )
        }),
    }
}

/// One network's section.
pub fn network_requests(
    network: &str,
    result: nest_core::Result<Vec<JoinRequest>>,
) -> NetworkRequests {
    let shown = clean_name(network);
    let mut section = NetworkRequests {
        title: format!("Network “{shown}”"),
        network: network.to_owned(),
        error: None,
        empty: None,
        rows: Vec::new(),
        more: None,
    };
    let mut requests = match result {
        Ok(r) => r,
        Err(e) => {
            section.error = Some(ray_error(&e));
            return section;
        }
    };
    // Oldest first, then by id: a stable order between reloads.
    requests.sort_by(|a, b| {
        b.waiting_secs
            .cmp(&a.waiting_secs)
            .then_with(|| a.short_id.cmp(&b.short_id))
    });
    if requests.is_empty() {
        section.empty = Some("No join requests.".to_owned());
    }
    let total = requests.len();
    section.rows = requests
        .iter()
        // RayAdmin keeps only hex ids; a row needs the exact shape the
        // action accepts, or it could never be acted on.
        .filter(|r| check_short_id(&r.short_id).is_ok())
        .take(MAX_ROWS)
        .map(|r| request_row(&shown, r))
        .collect();
    let left = total - section.rows.len();
    if left > 0 {
        section.more = Some(format!(
            "{left} more not shown here; see `nestwork requests` for this network."
        ));
    }
    section
}

fn request_row(network_shown: &str, r: &JoinRequest) -> RequestRow {
    let claims = claims(r.hostname.as_deref());
    let id = r.short_id.clone();
    RequestRow {
        confirm_approve: format!(
            "Approve join request {id} on “{network_shown}”? It {claims}; it joins the network."
        ),
        confirm_deny: format!("Deny join request {id} on “{network_shown}”? It {claims}."),
        seen: format!("waiting {}", duration_text(r.waiting_secs)),
        claims,
        id,
    }
}

/// The engine list when it could not be read.
pub fn engine_list_error(e: &NestError) -> EngineList {
    EngineList {
        message: Some(engine_error(e)),
        rows: Vec::new(),
        more: None,
    }
}

/// The engine list from `pending` (oldest first, as the engine sends it);
/// `now` is Unix seconds.
pub fn engine_list(pending: &[EngineEntry], now: u64) -> EngineList {
    let usable: Vec<&EngineEntry> = pending
        .iter()
        .filter(|e| e.state == EntryState::Pending && check_fingerprint(&e.fingerprint).is_ok())
        .collect();
    let rows: Vec<EngineRow> = usable
        .iter()
        .take(MAX_ROWS)
        .map(|e| engine_row(e, now))
        .collect();
    let left = pending.len() - rows.len();
    EngineList {
        message: rows.is_empty().then(|| "No engines waiting.".to_owned()),
        more: (left > 0).then(|| format!("{left} more not shown here; see `nestwork pending`.")),
        rows,
    }
}

fn engine_row(e: &EngineEntry, now: u64) -> EngineRow {
    let fp = e.fingerprint.clone();
    let short = format!(
        "{}…",
        &fp[..FINGERPRINT_PREFIX.len() + SHORT_FINGERPRINT_CHARS]
    );
    let claims = claims(Some(&e.name));
    let endpoint = {
        let id = clean_name(&e.endpoint_id);
        let id: String = id.chars().take(SHORT_ID_LEN).collect();
        if id.trim().is_empty() {
            String::new()
        } else {
            format!("claims Rayfish id {id}")
        }
    };
    let seen = match e.first_seen {
        0 => "first seen: unknown".to_owned(),
        t if t >= now => "first seen just now".to_owned(),
        t => format!("first seen {} ago", duration_text(now - t)),
    };
    EngineRow {
        confirm_approve: format!(
            "Approve engine {short}? It {claims}. Approved engines can use this Mac's \
             clipboard sync and services."
        ),
        confirm_deny: format!(
            "Deny engine {short}? It {claims}. It stays refused until you approve it."
        ),
        fingerprint: fp,
        short,
        claims,
        endpoint,
        seen,
    }
}

/// Rayfish errors for the page.
fn ray_error(e: &NestError) -> String {
    match e {
        NestError::RayUnavailable { .. } => "Rayfish is not running.".to_owned(),
        other => clean_message(&other.to_string()),
    }
}

/// Engine errors for the page.
fn engine_error(e: &NestError) -> String {
    match e {
        NestError::EngineUnavailable { .. } => "Nestwork engine is not running.".to_owned(),
        other => clean_message(&other.to_string()),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

/// What the Approvals window calls: Rayfish (reads + operator changes) and
/// the engine's control socket, one action at a time.
#[derive(Debug)]
pub struct Approvals {
    admin: RayAdmin,
    control: ControlClient,
    busy: InFlight,
}

impl Approvals {
    pub fn new(admin: RayAdmin, control: ControlClient) -> Self {
        Self {
            admin,
            control,
            busy: InFlight::new(),
        }
    }

    /// Both lists, read now. Each list reports its own failure.
    pub async fn load(&self) -> ApprovalsPage {
        let rayfish = self.load_rayfish().await;
        let engine = match self.control.pending().await {
            Ok(entries) => engine_list(&entries, unix_now()),
            Err(e) => engine_list_error(&e),
        };
        ApprovalsPage { rayfish, engine }
    }

    async fn load_rayfish(&self) -> RayList {
        let overview = match self.admin.client().overview().await {
            Ok(o) => o,
            Err(e) => return ray_list_error(&e),
        };
        let mut names: Vec<String> = overview
            .networks
            .iter()
            .filter(|n| n.is_coordinator())
            .map(|n| n.name.clone())
            .collect();
        names.sort();
        names.dedup();
        let hidden = names.len().saturating_sub(MAX_NETWORKS);
        let mut networks = Vec::new();
        for name in names.into_iter().take(MAX_NETWORKS) {
            let result = self.admin.requests(&name).await;
            networks.push((name, result));
        }
        ray_list(networks, hidden, super::Platform::current())
    }

    /// Approve (`approve == true`) or deny the join request `id` on
    /// `network`. Sends nothing unless exactly one listed request has
    /// exactly this id and none claims it as its hostname (Rayfish matches
    /// an exact hostname before an id, rf:src/daemon/mod.rs:522-551).
    pub async fn decide_request(&self, network: &str, id: &str, approve: bool) -> Outcome {
        if let Err(m) = check_network(network).and_then(|()| check_short_id(id)) {
            return Outcome::failed(m);
        }
        let Some(_slot) = self.busy.try_start() else {
            return Outcome::busy();
        };
        let shown = clean_name(network);
        let handled = || {
            Outcome::new(
                OutcomeKind::Handled,
                format!(
                    "Join request {id} on “{shown}” was already handled; the list was refreshed."
                ),
            )
        };
        match self.admin.requests(network).await {
            Ok(list) => {
                let same_id = list.iter().filter(|r| r.short_id == id).count();
                if same_id == 0 {
                    return handled();
                }
                if same_id > 1 {
                    return Outcome::failed(format!(
                        "{same_id} join requests on “{shown}” have the id {id}; nothing was sent. \
                         Use `nestwork requests`."
                    ));
                }
                if list.iter().any(|r| r.hostname.as_deref() == Some(id)) {
                    return Outcome::failed(format!(
                        "Another join request on “{shown}” claims {id} as its name, so Rayfish \
                         could pick it instead; nothing was sent. Deny that request first."
                    ));
                }
            }
            Err(e) => return Outcome::failed(ray_error(&e)),
        }
        let result = if approve {
            self.admin.accept_request(network, id).await
        } else {
            self.admin.deny_request(network, id).await
        };
        match result {
            Ok(d) if d.request.short_id == id => {
                let verb = if approve { "Approved" } else { "Denied" };
                let mut msg = format!("{verb} join request {id} on “{shown}”.");
                if !d.message.trim().is_empty() {
                    msg.push_str(" Rayfish: ");
                    msg.push_str(&d.message);
                }
                Outcome::new(OutcomeKind::Done, clean_message(&msg))
            }
            // The request changed between our check and RayAdmin's (a
            // newcomer claimed this id as its name): say so plainly.
            // On approve, that other device is now a member: say so loudly
            // and how to remove it (ids only in the hint, never names).
            Ok(d) if approve => Outcome::failed(format!(
                "Rayfish approved request {other} instead of {id}. If you do not know device \
                 {other}, remove it now with `ray kick <network> {other}`; then check the list.",
                other = d.request.short_id
            )),
            Ok(d) => Outcome::failed(format!(
                "Rayfish denied request {} instead of {id}; check the list.",
                d.request.short_id
            )),
            Err(e) => match self.admin.requests(network).await {
                Ok(list) if !list.iter().any(|r| r.short_id == id) => handled(),
                _ => Outcome::failed(ray_error(&e)),
            },
        }
    }

    /// Approve or deny the pending engine with this full fingerprint. Sends
    /// nothing unless the engine lists it as pending (`approve` would also
    /// take a denied one, and silently accept an approved one).
    pub async fn decide_engine(&self, fingerprint: &str, approve: bool) -> Outcome {
        if let Err(m) = check_fingerprint(fingerprint) {
            return Outcome::failed(m);
        }
        let Some(_slot) = self.busy.try_start() else {
            return Outcome::busy();
        };
        let short = format!(
            "{}…",
            &fingerprint[..FINGERPRINT_PREFIX.len() + SHORT_FINGERPRINT_CHARS]
        );
        let handled = |state: Option<EntryState>| {
            let now = match state {
                Some(EntryState::Approved) => " (it is approved now)",
                Some(EntryState::Denied) => " (it is denied now)",
                _ => "",
            };
            Outcome::new(
                OutcomeKind::Handled,
                format!("Engine {short} was already handled{now}; the list was refreshed."),
            )
        };
        match self.pending_state(fingerprint).await {
            Ok(Some(EntryState::Pending)) => {}
            Ok(state) => return handled(state),
            Err(e) => return Outcome::failed(engine_error(&e)),
        }
        let result = if approve {
            self.control.approve(fingerprint, None).await
        } else {
            self.control.deny(fingerprint).await
        };
        match result {
            Ok(_) => {
                let verb = if approve { "Approved" } else { "Denied" };
                Outcome::new(OutcomeKind::Done, format!("{verb} engine {short}."))
            }
            Err(e) => match self.pending_state(fingerprint).await {
                Ok(state) if state != Some(EntryState::Pending) => handled(state),
                _ => Outcome::failed(engine_error(&e)),
            },
        }
    }

    /// The engine's state for exactly this fingerprint; `None` when it is
    /// not listed (or the lookup matched another one).
    async fn pending_state(&self, fingerprint: &str) -> nest_core::Result<Option<EntryState>> {
        match self.control.lookup(fingerprint).await {
            Ok(e) if e.fingerprint == fingerprint => Ok(Some(e.state)),
            Ok(_) | Err(NestError::UnknownEngine { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

// Unix only until the Windows app slices (plan-xplat X-WA*): these tests use
// the fake Rayfish daemon (a Unix socket) or macOS paths and tools.
#[cfg(all(test, unix))]
mod tests;
