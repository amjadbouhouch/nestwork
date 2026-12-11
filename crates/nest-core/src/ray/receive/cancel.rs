//! Cancel of a receive and of a queued offer (F-3, orchestrator decision
//! F-3). **High review**: it picks the offer Rayfish drops, and keeps the
//! engine from saving a file the user canceled.
//!
//! - **A receive** ([`cancel_receive`]): `CancelTransfer` on a transfer a
//!   fresh listing shows incoming and moving. Rayfish answers at once and
//!   cancels the receive task (rf:src/daemon/file_service.rs:1706-1712);
//!   the task's select then ends, the transfer is marked failed ("receive
//!   canceled", rf:src/daemon/file_service/receive.rs:279-287, 354-357,
//!   rf:src/daemon/transfers.rs:374-378) and, in the same synchronous step,
//!   the offer guard puts the offer back at the end of the queue under its
//!   old id (rf:src/daemon/file_service.rs:330-354). So the cancel reads
//!   the lists every [`CANCEL_POLL`] until the transfer is no longer
//!   listed moving, then reads them once more (and again, within
//!   [`CANCEL_RETURN_WAIT`] in all, until an offer shows) and takes, among
//!   the waiting offers like it (sender, name, size) that were not waiting
//!   before the cancel, the lowest id no other cancel in this process
//!   took. Offer ids only grow: one counter, `fetch_add` for every new
//!   offer (rf:src/daemon/file_service.rs:814, 1320), started past every
//!   saved offer (762-765); the offer that returns is older than its
//!   receive, so its id is lower than that of any offer like it that
//!   arrived during the cancel.
//! - **Held**: from before the stop, the running engine accepts no offer
//!   like it that was not waiting before ([`ReceiveState::hold`]) until
//!   [`HOLD_FOR`] after the cancel ended; each one it sees is marked tried
//!   and waits with [`LIKE_CANCELED`].
//! - **Remembered across restarts** ([`CanceledOffer`] in
//!   `files-canceled.toml`, a private file, the newest
//!   [`MAX_CANCELED_KEPT`]): the offer found is written before its reject
//!   and dropped once rejected. The engine reads the list at every check,
//!   never accepts a listed offer on its own, rejects it again, and drops
//!   the entry once Rayfish no longer lists the offer. Offer ids survive a
//!   Rayfish restart (rf:src/daemon/file_service.rs:762-765: "Preserve
//!   incoming IDs"), but a new offer may take the id of one gone before the
//!   restart, so an entry matches only with the same sender, name and size
//!   too. A cancel that did not see its offer again writes an entry
//!   without an id: offers like it wait with [`LIKE_CANCELED`] for
//!   [`HOLD_FOR`].
//! - **A queued offer** ([`cancel_offer`], the window's Cancel on a
//!   `Queued` row): marked tried and remembered before its `RejectFile`, so
//!   a slot freeing at that moment does not start it.
//!
//! Logs carry ids and error kinds only.

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{
    CANCEL_POLL, CANCEL_RETURN_WAIT, HOLD_FOR, MAX_REMEMBERED, Receiver, error_kind, unix_now,
};
use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::identity::private_fs;
use crate::ray::model::clean_message;
use crate::ray::mutate::RayAdmin;
use crate::ray::transfer::{FileQueues, IncomingFile, Transfer, TransferState};

/// Why an offer like a receive the user canceled waits (F-3): it is never
/// accepted on its own.
pub const LIKE_CANCELED: &str = "Like a file you canceled";

/// Why a canceled offer still waits before Nestwork tried to reject it
/// again (after an engine restart, say).
pub const NOT_REJECTED_YET: &str = "Canceled; Nestwork rejects it again";

/// Why a canceled offer still waits after its reject failed.
pub fn not_rejected(why: &str) -> String {
    format!(
        "Canceled; Nestwork could not reject it: {}",
        clean_message(why)
    )
}

/// Canceled offers `files-canceled.toml` keeps at most (the oldest go).
pub const MAX_CANCELED_KEPT: usize = 256;

/// Largest `files-canceled.toml` read.
const MAX_CANCELED_LEN: u64 = 1024 * 1024;

/// How long the CLI and the app wait for the engine's `FilesCancel`.
pub const CANCEL_REPLY_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Outcomes

/// What a Cancel of a receive (or of a queued offer) did (F-3; crosses the
/// control socket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReceiveCanceled {
    /// Stopped, and its offer `offer` rejected: nothing is saved.
    Rejected {
        #[serde(default)]
        offer: u64,
    },
    /// Stopped; rejecting its offer failed (`why`, cleaned). It waits for
    /// Accept or Reject; the engine never saves it on its own and tries the
    /// reject again at each check.
    RejectFailed {
        #[serde(default)]
        offer: u64,
        #[serde(default)]
        why: String,
    },
    /// Stopped; Rayfish did not list its offer again within
    /// [`CANCEL_RETURN_WAIT`] (nothing was rejected; the engine saves no
    /// offer like it on its own for [`HOLD_FOR`]).
    NotListed,
    /// The receive ended before the cancel ([`super::FINISHED_FIRST`]);
    /// nothing was rejected.
    FinishedFirst,
    /// An outcome this build does not know.
    #[serde(other)]
    Unknown,
}

impl ReceiveCanceled {
    /// Second fence for text that crossed the control socket.
    pub fn cleaned(self) -> Self {
        match self {
            ReceiveCanceled::RejectFailed { offer, why } => ReceiveCanceled::RejectFailed {
                offer,
                why: clean_message(&why),
            },
            other => other,
        }
    }
}

/// What a Cancel did (F-3): a send from here, or a receive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Canceled {
    /// Rayfish's answer (cleaned); `moving`: the device was fetching it
    /// (Rayfish drops only this machine's copy: it may still arrive,
    /// rf:src/daemon/file_service.rs:1700-1732).
    Send {
        message: String,
        moving: bool,
    },
    Receive(ReceiveCanceled),
}

// ---------------------------------------------------------------------------
// For the CLI and the app

/// Cancel transfer `id` for the CLI and the app (F-3). A send from here:
/// [`RayAdmin::cancel_transfer`]. A receive: through the running engine
/// (`FilesCancel`, which holds its offer from auto-accept), else, when no
/// engine answers or it does not know the request, here
/// ([`cancel_receive`]; nothing else accepts on its own then, but an older
/// engine might, in the moment between the stop and the reject).
pub async fn cancel_file(paths: Option<&Paths>, admin: &RayAdmin, id: u64) -> Result<Canceled> {
    let list = admin.client().list_files(None).await?;
    let t = list
        .transfers
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| not_cancelable(id))?;
    if t.outgoing {
        let moving = t.state == TransferState::Transferring;
        let message = admin.cancel_transfer(id).await?;
        return Ok(Canceled::Send { message, moving });
    }
    if t.state == TransferState::Done {
        return Ok(Canceled::Receive(ReceiveCanceled::FinishedFirst));
    }
    if let Some(paths) = paths {
        let client = crate::control::client::ControlClient::new(paths)
            .with_reply_timeout(CANCEL_REPLY_TIMEOUT);
        match client.files_cancel(id).await {
            Ok(Some(done)) => return Ok(Canceled::Receive(done)),
            Ok(None) | Err(NestError::EngineUnavailable { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    cancel_listed(paths, admin, &list, id, None, CancelWait::default())
        .await
        .map(Canceled::Receive)
}

/// Cancel the queued offer `id` for the app (F-3; the window's Cancel on a
/// `Queued` row): through the running engine (`FilesCancelOffer`, which
/// marks it first), else here ([`cancel_offer`]).
pub async fn cancel_queued(
    paths: Option<&Paths>,
    admin: &RayAdmin,
    id: u64,
) -> Result<ReceiveCanceled> {
    if let Some(paths) = paths {
        let client = crate::control::client::ControlClient::new(paths)
            .with_reply_timeout(CANCEL_REPLY_TIMEOUT);
        match client.files_cancel_offer(id).await {
            Ok(Some(done)) => return Ok(done),
            Ok(None) | Err(NestError::EngineUnavailable { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    cancel_offer(paths, admin, id, None).await
}

fn not_cancelable(id: u64) -> NestError {
    NestError::NoMatch(format!(
        "no file with id {id} is being sent or received; `nestwork files` lists them"
    ))
}

// ---------------------------------------------------------------------------
// Cancel of a receive

/// How long a cancel of a receive waits for its offer, and how often it
/// looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelWait {
    pub wait: Duration,
    pub poll: Duration,
}

impl Default for CancelWait {
    fn default() -> Self {
        Self {
            wait: CANCEL_RETURN_WAIT,
            poll: CANCEL_POLL,
        }
    }
}

/// Cancel the receive `id` and drop its file (module docs). `paths`: where
/// the offer is remembered across restarts; `receiver`: the running
/// auto-accept, which holds offers like it from before the stop, also when
/// the reject fails (the offer then waits with the reason).
pub async fn cancel_receive(
    paths: Option<&Paths>,
    admin: &RayAdmin,
    id: u64,
    receiver: Option<&Receiver>,
    wait: CancelWait,
) -> Result<ReceiveCanceled> {
    let list = admin.client().list_files(None).await?;
    cancel_listed(paths, admin, &list, id, receiver, wait).await
}

/// [`cancel_receive`] on a fresh listing.
async fn cancel_listed(
    paths: Option<&Paths>,
    admin: &RayAdmin,
    list: &FileQueues,
    id: u64,
    receiver: Option<&Receiver>,
    wait: CancelWait,
) -> Result<ReceiveCanceled> {
    let t = list
        .transfers
        .iter()
        .find(|t| t.id == id && !t.outgoing)
        .ok_or_else(|| {
            NestError::NoMatch(format!(
                "no file with id {id} is being received; `nestwork files` lists them"
            ))
        })?;
    match t.state {
        TransferState::Done => return Ok(ReceiveCanceled::FinishedFirst),
        TransferState::Failed => {
            return Err(NestError::NoMatch(format!(
                "file {id} is no longer being received"
            )));
        }
        TransferState::Offered | TransferState::Transferring => {}
    }
    let before: BTreeSet<u64> = list.waiting.iter().map(|f| f.id).collect();
    let ticket = receiver.map(|r| r.state().hold(t, before.clone()));
    let found = stop_and_find(admin, t, &before, wait, receiver).await;
    if let (Some(r), Some(ticket)) = (receiver, ticket) {
        let mut s = r.state();
        match &found {
            Ok(Found::FinishedFirst) => s.unhold(ticket),
            Ok(Found::Offer(offer)) => s.release(ticket, Some(*offer), unix_now()),
            Ok(Found::NotListed) | Err(_) => s.release(ticket, None, unix_now()),
        }
    }
    let done = finish_cancel(paths, admin, receiver, t, found).await;
    if let Some(r) = receiver {
        r.wake();
    }
    done
}

/// What the stop found.
#[derive(Debug)]
enum Found {
    Offer(u64),
    FinishedFirst,
    NotListed,
}

/// `CancelTransfer` on the receive `t`; then read the lists every
/// `wait.poll` until it is no longer listed moving, then until an offer
/// like it shows (module docs), within `wait.wait` in all.
async fn stop_and_find(
    admin: &RayAdmin,
    t: &Transfer,
    before: &BTreeSet<u64>,
    wait: CancelWait,
    receiver: Option<&Receiver>,
) -> Result<Found> {
    tracing::info!(id = t.id, "canceling a receive");
    let deadline = tokio::time::Instant::now() + wait.wait;
    if let Err(e) = admin.stop_receive(t).await {
        // Rayfish refuses a receive that just ended ("no active transfer").
        if let Ok(list) = admin.client().list_files(None).await
            && listed_state(&list, t.id) == Some(TransferState::Done)
        {
            return Ok(Found::FinishedFirst);
        }
        return Err(e);
    }
    let mut stopped = false;
    loop {
        tokio::time::sleep(wait.poll).await;
        if let Ok(list) = admin.client().list_files(None).await {
            if stopped {
                let like: Vec<u64> = list
                    .waiting
                    .iter()
                    .filter(|f| super::offer_like(f, &t.peer.id, &t.name, t.size, before))
                    .map(|f| f.id)
                    .collect();
                if let Some(r) = receiver {
                    r.state().like_canceled(&like);
                }
                if let Some(offer) = claim(admin, &like) {
                    return Ok(Found::Offer(offer));
                }
            } else {
                match listed_state(&list, t.id) {
                    // A receive that finished in the same moment counts as
                    // finished (rf:src/daemon/file_service/receive.rs:279-286).
                    Some(TransferState::Done) => return Ok(Found::FinishedFirst),
                    Some(TransferState::Offered | TransferState::Transferring) => {}
                    // Failed, or gone: the task ended; the offer is back
                    // (or is put back in the same step), so read once more.
                    Some(TransferState::Failed) | None => stopped = true,
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Found::NotListed);
        }
    }
}

fn listed_state(list: &FileQueues, id: u64) -> Option<TransferState> {
    list.transfers
        .iter()
        .find(|x| x.id == id && !x.outgoing)
        .map(|x| x.state)
}

/// Reject the offer found (remembered first, in `paths`).
async fn finish_cancel(
    paths: Option<&Paths>,
    admin: &RayAdmin,
    receiver: Option<&Receiver>,
    t: &Transfer,
    found: Result<Found>,
) -> Result<ReceiveCanceled> {
    match found? {
        Found::FinishedFirst => Ok(ReceiveCanceled::FinishedFirst),
        Found::NotListed => {
            tracing::warn!("a canceled receive's offer was not listed again; it is not rejected");
            if let Some(paths) = paths {
                remember(paths, CanceledOffer::of(t, None, unix_now())).await;
            }
            Ok(ReceiveCanceled::NotListed)
        }
        Found::Offer(offer) => {
            let entry = CanceledOffer::of(t, Some(offer), unix_now());
            reject(paths, admin, receiver, entry).await
        }
    }
}

/// Remember `entry` (its offer id set), then reject it; forget it once
/// rejected. A failed reject leaves it waiting with the reason.
async fn reject(
    paths: Option<&Paths>,
    admin: &RayAdmin,
    receiver: Option<&Receiver>,
    entry: CanceledOffer,
) -> Result<ReceiveCanceled> {
    let offer = entry.id.unwrap_or_default();
    // Busy first: the engine's check must not reject it in between.
    set_busy(admin, offer, true);
    if let Some(paths) = paths {
        remember(paths, entry.clone()).await;
    }
    let done = admin.reject_listed(offer).await;
    set_busy(admin, offer, false);
    match done {
        Ok(_) => {
            tracing::info!(offer, "canceled offer rejected");
            unclaim(admin, offer);
            if let Some(paths) = paths {
                change(paths, move |offers| offers.retain(|o| *o != entry)).await;
            }
            Ok(ReceiveCanceled::Rejected { offer })
        }
        Err(e) => {
            tracing::info!(
                offer,
                error = error_kind(&e),
                "rejecting a canceled offer failed; it waits"
            );
            let why = clean_message(&e.to_string());
            if let Some(r) = receiver {
                r.state().note_offer(offer, not_rejected(&why));
            }
            Ok(ReceiveCanceled::RejectFailed { offer, why })
        }
    }
}

// ---------------------------------------------------------------------------
// Cancel of a queued offer

/// Reject the waiting offer `id` (the window's Cancel on a queued offer):
/// marked never to be accepted on its own (`receiver`) and remembered
/// (`paths`) before the `RejectFile`. Refused when the engine already
/// started accepting it (it is then a receive, with its own Cancel).
pub async fn cancel_offer(
    paths: Option<&Paths>,
    admin: &RayAdmin,
    id: u64,
    receiver: Option<&Receiver>,
) -> Result<ReceiveCanceled> {
    let list = admin.client().list_files(None).await?;
    let f = list.waiting_file(id).ok_or_else(|| {
        NestError::NoMatch(format!(
            "file {id} is no longer waiting; `nestwork files` lists it"
        ))
    })?;
    if let Some(r) = receiver
        && !r.state().cancel_offer(id)
    {
        return Err(NestError::NoMatch(format!(
            "file {id} started arriving; cancel it under Transfers"
        )));
    }
    tracing::info!(offer = id, "canceling a queued offer");
    let done = reject(
        paths,
        admin,
        receiver,
        CanceledOffer::of_offer(f, unix_now()),
    )
    .await;
    if let Some(r) = receiver {
        r.wake();
    }
    done
}

// ---------------------------------------------------------------------------
// Offers two cancels must not both take

/// An offer of one Rayfish (its socket: tests run several fakes in one
/// process).
type OfferKey = (PathBuf, u64);

fn key(admin: &RayAdmin, id: u64) -> OfferKey {
    (admin.client().socket().to_path_buf(), id)
}

/// Offers a cancel in this process took (a rejected one is let go:
/// Rayfish dropped it).
static CLAIMED: Mutex<VecDeque<OfferKey>> = Mutex::new(VecDeque::new());

/// Offers whose reject a cancel sends now (the engine's check does not
/// send its own then).
static BUSY: Mutex<BTreeSet<OfferKey>> = Mutex::new(BTreeSet::new());

/// Take the lowest of `ids` no other cancel took.
fn claim(admin: &RayAdmin, ids: &[u64]) -> Option<u64> {
    let mut claimed = CLAIMED.lock().unwrap_or_else(|e| e.into_inner());
    let id = ids
        .iter()
        .copied()
        .filter(|i| !claimed.contains(&key(admin, *i)))
        .min()?;
    claimed.push_back(key(admin, id));
    while claimed.len() > MAX_REMEMBERED {
        claimed.pop_front();
    }
    Some(id)
}

fn unclaim(admin: &RayAdmin, id: u64) {
    let k = key(admin, id);
    CLAIMED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|i| *i != k);
}

fn set_busy(admin: &RayAdmin, id: u64, on: bool) {
    let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if on {
        busy.insert(key(admin, id));
    } else {
        busy.remove(&key(admin, id));
    }
}

fn is_busy(admin: &RayAdmin, id: u64) -> bool {
    BUSY.lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&key(admin, id))
}

// ---------------------------------------------------------------------------
// The list kept across restarts

/// One offer of a receive the user canceled (`files-canceled.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanceledOffer {
    /// Rayfish's offer id; None: the cancel did not see its offer again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// The sender (Rayfish's short id), the name as listed and the size.
    #[serde(default)]
    pub peer: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// Unix seconds when it was canceled.
    #[serde(default)]
    pub at: u64,
}

impl CanceledOffer {
    fn of(t: &Transfer, id: Option<u64>, now: u64) -> Self {
        Self {
            id,
            peer: t.peer.id.clone(),
            name: t.name.clone(),
            size: t.size,
            at: now,
        }
    }

    fn of_offer(f: &IncomingFile, now: u64) -> Self {
        Self {
            id: Some(f.id),
            peer: f.from.id.clone(),
            name: f.name.clone(),
            size: f.size,
            at: now,
        }
    }

    fn like(&self, f: &IncomingFile) -> bool {
        f.from.id == self.peer && f.name == self.name && f.size == self.size
    }

    /// The waiting offer `f` is this canceled offer.
    pub fn is(&self, f: &IncomingFile) -> bool {
        self.id == Some(f.id) && self.like(f)
    }

    /// The waiting offer `f` is like a canceled receive whose offer was
    /// not seen again (until [`HOLD_FOR`] after it).
    pub fn resembles(&self, f: &IncomingFile) -> bool {
        self.id.is_none() && self.like(f)
    }

    /// Still in force at unix time `now` (an entry without an id lasts
    /// [`HOLD_FOR`]).
    pub fn current(&self, now: u64) -> bool {
        self.id.is_some() || now < self.at.saturating_add(HOLD_FOR.as_secs())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CanceledFile {
    #[serde(default)]
    offers: Vec<CanceledOffer>,
}

/// Serializes this process's changes of the file.
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// Read `files-canceled.toml` (blocking). Missing → empty. Errors: refused
/// by [`private_fs`] (not private, a symlink, unreadable) or not valid.
pub fn read_canceled(paths: &Paths) -> Result<Vec<CanceledOffer>> {
    let path = paths.files_canceled();
    let bytes = match private_fs::read_private_file(&path, MAX_CANCELED_LEN) {
        Ok(b) => b,
        Err(NestError::NotFound { .. }) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| NestError::Config(format!("{} is not UTF-8", path.display())))?;
    let file: CanceledFile = toml::from_str(&text)
        .map_err(|_| NestError::Config(format!("{} is not valid TOML", path.display())))?;
    let mut offers = file.offers;
    let extra = offers.len().saturating_sub(MAX_CANCELED_KEPT);
    offers.drain(..extra);
    Ok(offers)
}

/// Change the list (blocking): read it (one that cannot be read starts
/// empty), change it, keep the newest [`MAX_CANCELED_KEPT`], write it
/// atomically as a private file in the private home, or remove it when
/// empty.
pub fn change_canceled(paths: &Paths, change: impl FnOnce(&mut Vec<CanceledOffer>)) -> Result<()> {
    let _one = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let read = read_canceled(paths);
    let existed = matches!(&read, Ok(o) if !o.is_empty());
    let mut offers = read.unwrap_or_default();
    let before = offers.clone();
    change(&mut offers);
    let extra = offers.len().saturating_sub(MAX_CANCELED_KEPT);
    offers.drain(..extra);
    if offers == before && existed {
        return Ok(());
    }
    let path = paths.files_canceled();
    if offers.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(NestError::Io(e)),
        };
    }
    private_fs::ensure_private_dir(paths.home())?;
    let text = toml::to_string(&CanceledFile { offers })
        .map_err(|e| NestError::Config(format!("canceled files: {e}")))?;
    let body = format!(
        "# Offers of files you canceled; Nestwork rejects them and never saves them on its own.\n{text}"
    );
    private_fs::write_private_file_atomic(&path, body.as_bytes())?;
    Ok(())
}

/// [`change_canceled`] in a worker thread; a failure is logged (the engine
/// still holds the offer for this run).
async fn change(paths: &Paths, edit: impl FnOnce(&mut Vec<CanceledOffer>) + Send + 'static) {
    let paths = paths.clone();
    let done = tokio::task::spawn_blocking(move || change_canceled(&paths, edit)).await;
    match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(
            error = error_kind(&e),
            "could not update the list of canceled files"
        ),
        Err(_) => tracing::warn!("could not update the list of canceled files"),
    }
}

async fn remember(paths: &Paths, entry: CanceledOffer) {
    change(paths, move |offers| {
        offers.retain(|o| *o != entry);
        offers.push(entry);
    })
    .await;
}

/// The engine's check (F-3): read the list into the state (offers on it
/// are never accepted on its own), reject again each listed offer whose
/// reject no cancel sends now, and drop the entries Rayfish no longer
/// lists, the rejected ones and those without an id past [`HOLD_FOR`].
/// `q` was read at unix time `listed_at`: an entry written since (or in
/// the second before) is not dropped for missing from it.
pub(super) async fn check_canceled(receiver: &Receiver, q: &FileQueues, listed_at: u64) {
    let paths = receiver.paths.clone();
    let read = tokio::task::spawn_blocking(move || read_canceled(&paths)).await;
    let list = match read {
        Ok(Ok(list)) => list,
        Ok(Err(e)) => {
            if receiver.state().canceled_unreadable(true) {
                tracing::warn!(
                    error = error_kind(&e),
                    "the list of canceled files is not readable; the engine keeps the last one it read"
                );
            }
            return;
        }
        Err(_) => return,
    };
    receiver.state().canceled_unreadable(false);
    let now = unix_now();
    let mut gone: Vec<CanceledOffer> = list
        .iter()
        .filter(|e| match e.id {
            Some(_) => e.at.saturating_add(1) < listed_at && !q.waiting.iter().any(|f| e.is(f)),
            None => !e.current(now),
        })
        .cloned()
        .collect();
    receiver.state().set_canceled(list.clone(), now);
    for e in &list {
        let Some(id) = e.id else { continue };
        if gone.contains(e)
            || is_busy(&receiver.opts.admin, id)
            || !q.waiting.iter().any(|f| e.is(f))
        {
            continue;
        }
        match receiver.opts.admin.reject_listed(id).await {
            Ok(_) => {
                tracing::info!(offer = id, "a canceled offer was rejected again");
                gone.push(e.clone());
            }
            Err(err) => {
                tracing::debug!(
                    offer = id,
                    error = error_kind(&err),
                    "rejecting a canceled offer again failed; it waits"
                );
                receiver
                    .state()
                    .note_offer(id, not_rejected(&err.to_string()));
            }
        }
    }
    if !gone.is_empty() {
        change(&receiver.paths, move |offers| {
            offers.retain(|o| !gone.contains(o));
        })
        .await;
    }
}
