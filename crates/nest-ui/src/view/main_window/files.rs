//! The main window's files: the Files page (files waiting for this
//! computer, received files, transfers, queued sends, the "Require
//! approval" switch) and a device's SEND FILES area (slices F-1, F-2).
//! nest-app's `commands/main_window.rs` wires these to Tauri; every
//! decision is here.
//!
//! F-2 (owner decision 2026-12-10): files dropped while a device is chosen
//! are sent at once; on the receiving side the engine saves files into
//! Downloads unless "Require approval" is on (`nest_core::ray::receive`).
//!
//! F-3: an offer the engine only holds for a free receive slot is no
//! question: it is listed under Transfers as `Queued` with one Cancel
//! (which rejects it), and not counted as waiting ([`waiting_count`]). A
//! receive Rayfish lists as moving gets Cancel too, which stops it and
//! drops its file (`nest_core::ray::receive::cancel_file`).
//!
//! Boundaries:
//! - **Paths never come from the page.** Files dropped on the window arrive
//!   through Tauri's native drag-and-drop event, in Rust; they are kept here
//!   ([`FileActions::stage`]) and the page sees only their names, counted
//!   and cleaned. The page sends back a drop number and a device key; the
//!   paths are taken from here ([`FileActions::take_staged`]).
//! - **Accept and reject send only an id the last reading lists as
//!   waiting** ([`waiting_target`]); Cancel only the id of a send from here
//!   the last reading lists as offered or moving, or of a receive it lists
//!   as moving ([`cancel_target`]); `RayAdmin` checks each again against a
//!   fresh `ListFiles`. Cancel on a queued offer is a reject of that offer.
//! - **"Show in folder"** takes a received file's number; the path comes
//!   from the engine's view and is checked here ([`reveal_target`]): a
//!   regular file, not a link, directly in the Downloads folder.
//! - File names and machine names are peer text: cleaned in
//!   `nest_core::ray::transfer` / `receive`, cleaned again here when they
//!   are local names, and inserted by the page with `textContent` only.
//! - Nothing here logs a file name or content.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nest_core::ray::model::{clean_message, clean_text_max};
use nest_core::ray::receive::{Canceled, FINISHED_FIRST, ReceiveCanceled, ReceiveView};
use nest_core::ray::transfer::{
    Accepted, FileQueues, MAX_SHOWN_NAME_CHARS, SentFile, TransferState, format_size,
};
use serde::Serialize;

use crate::view::{EngineState, FilesReading, Platform};

/// Files one drop may hold; the rest are left out and the drop says so.
pub const MAX_DROP_FILES: usize = 50;

/// Send lines kept (newest first); older ones drop off.
pub const MAX_SEND_LINES: usize = 40;

/// Accepts or rejects running at the same time at most (one Rayfish
/// connection each).
pub const MAX_RUNNING_DECISIONS: usize = 4;

/// Outcome lines of accepts and rejects kept (newest first).
pub const MAX_RESULT_LINES: usize = 20;

/// A second "Show Downloads folder" click within this long is ignored (each
/// click would open another Finder / File Explorer window).
pub const SHOW_FOLDER_REPEAT: Duration = Duration::from_secs(2);

/// Names of a drop shown at most; the rest are counted.
pub const MAX_DROP_NAMES: usize = 8;

/// A "Require approval" click shows the state asked for this long at most
/// while the engine's view does not show it yet.
pub const APPROVAL_PENDING_FOR: Duration = Duration::from_secs(10);

/// What the Files page says when Rayfish's lists were not read yet.
pub const NOT_READ: &str = "Reading Rayfish's file lists…";

/// Files dropped on the window, waiting for a device to be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Staged {
    id: u64,
    paths: Vec<PathBuf>,
    /// Files past [`MAX_DROP_FILES`], left out.
    left_out: usize,
}

/// One file of a send, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SendEntry {
    ticket: u64,
    device: String,
    device_name: String,
    name: String,
    /// Transfers listed before the send started have ids up to this one;
    /// the send's own transfer has a larger id.
    floor: u64,
    /// Rayfish's transfer for this send, once a reading showed it.
    transfer: Option<u64>,
    state: SendState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SendState {
    /// Handing the file to Rayfish.
    Sending,
    /// Offered; the device has not started fetching it.
    Waiting {
        size: u64,
    },
    /// The device is offline; Rayfish offers it when it comes online.
    Queued {
        size: u64,
    },
    /// The device is fetching it.
    Moving {
        done: u64,
        size: u64,
    },
    /// The device has every byte.
    Sent,
    Failed(String),
    Canceled,
}

impl SendState {
    fn size(&self) -> Option<u64> {
        match self {
            SendState::Waiting { size }
            | SendState::Queued { size }
            | SendState::Moving { size, .. } => Some(*size),
            _ => None,
        }
    }
}

/// An accept or reject of one offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Reject,
    /// F-3: Cancel on a queued offer (a reject).
    Cancel,
}

/// The window's file actions: the staged drop, the sends it started, the
/// accepts, rejects and cancels running, and what the last ones said.
#[derive(Debug, Default)]
pub struct FileActions {
    staged: Option<Staged>,
    next_drop: u64,
    sends: VecDeque<SendEntry>,
    next_ticket: u64,
    running: HashMap<u64, Decision>,
    results: VecDeque<String>,
    folder_shown: Option<Instant>,
    /// Cancels running, by transfer id.
    canceling: BTreeSet<u64>,
    /// Transfers this window canceled (their `Failed` reads "Canceled"):
    /// sends, and (F-3) receives.
    canceled: BTreeSet<u64>,
    /// Of those, the ones canceled while the device was fetching. Rayfish
    /// only drops its own copy (rf:src/daemon/file_service.rs:1700-1732): a
    /// fetch already running may still finish, and the receiver is not told.
    canceled_moving: BTreeSet<u64>,
    /// The last "Require approval" click: the state asked for, and when.
    approval_asked: Option<(bool, Instant)>,
    /// What the last click saved without an engine (it applies at its start).
    approval_saved: Option<bool>,
    approval_error: Option<String>,
}

/// A ticket for one file of a send ([`FileActions::send_started`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendTicket(u64);

/// The largest transfer id a reading lists (0 without one): what a send
/// started now is told ([`FileActions::send_started`]).
pub fn transfer_floor(reading: &FilesReading) -> u64 {
    reading
        .queues()
        .and_then(|q| q.transfers.iter().map(|t| t.id).max())
        .unwrap_or(0)
}

fn local_name(path: &Path) -> String {
    path.file_name()
        .map(|n| clean_text_max(&n.to_string_lossy(), MAX_SHOWN_NAME_CHARS))
        .unwrap_or_else(|| "(no name)".to_owned())
}

impl FileActions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Files were dropped on the window: they replace any earlier drop not
    /// sent yet. Keeps the first [`MAX_DROP_FILES`]. Returns the drop's
    /// number, or None when nothing was dropped.
    pub fn stage(&mut self, mut paths: Vec<PathBuf>) -> Option<u64> {
        if paths.is_empty() {
            return None;
        }
        let left_out = paths.len().saturating_sub(MAX_DROP_FILES);
        paths.truncate(MAX_DROP_FILES);
        self.next_drop += 1;
        self.staged = Some(Staged {
            id: self.next_drop,
            paths,
            left_out,
        });
        Some(self.next_drop)
    }

    /// The paths of drop `id`, which is then gone. Error texts are fixed.
    pub fn take_staged(&mut self, id: u64) -> Result<Vec<PathBuf>, String> {
        match &self.staged {
            Some(s) if s.id == id => Ok(self.staged.take().map(|s| s.paths).unwrap_or_default()),
            _ => Err("Those files are no longer waiting to be sent; drop them again.".to_owned()),
        }
    }

    /// Forget drop `id` (the Clear button). Another drop stays.
    pub fn clear_staged(&mut self, id: u64) {
        if self.staged.as_ref().is_some_and(|s| s.id == id) {
            self.staged = None;
        }
    }

    /// The window closed: dropped files not sent are forgotten (a drop is
    /// sent only from the window it was dropped on). Sends, accepts and
    /// rejects that run on still report into the next window.
    pub fn window_closed(&mut self) {
        self.staged = None;
    }

    /// Whether a "Show Downloads folder" or "Show in folder" click at `now`
    /// opens a window: not within [`SHOW_FOLDER_REPEAT`] of the last one
    /// that did.
    pub fn show_folder(&mut self, now: Instant) -> bool {
        if self
            .folder_shown
            .is_some_and(|t| now.saturating_duration_since(t) < SHOW_FOLDER_REPEAT)
        {
            return false;
        }
        self.folder_shown = Some(now);
        true
    }

    /// One file of a send to `device` (key; `device_name` as shown) starts.
    /// `path` gives the name shown (its last component, cleaned); `floor`
    /// is [`transfer_floor`] of the reading now.
    pub fn send_started(
        &mut self,
        device: &str,
        device_name: &str,
        path: &Path,
        floor: u64,
    ) -> SendTicket {
        self.next_ticket += 1;
        self.sends.push_front(SendEntry {
            ticket: self.next_ticket,
            device: device.to_owned(),
            device_name: device_name.to_owned(),
            name: local_name(path),
            floor,
            transfer: None,
            state: SendState::Sending,
        });
        self.sends.truncate(MAX_SEND_LINES);
        SendTicket(self.next_ticket)
    }

    /// The send `ticket` ended: what Rayfish said, or why it failed (text
    /// cleaned here).
    pub fn send_finished(&mut self, ticket: SendTicket, result: Result<SentFile, String>) {
        let Some(e) = self.sends.iter_mut().find(|e| e.ticket == ticket.0) else {
            return;
        };
        e.state = match result {
            // Rayfish answers `queued …` when the machine has no live link
            // (rf:src/daemon/file_service.rs:1352-1362).
            Ok(sent) if sent.message.starts_with("queued ") => {
                e.name = sent.name;
                SendState::Queued { size: sent.size }
            }
            Ok(sent) => {
                e.name = sent.name;
                SendState::Waiting { size: sent.size }
            }
            Err(why) => SendState::Failed(clean_message(&why)),
        };
    }

    /// Follow each send in a reading of Rayfish's lists: a send is matched
    /// once with its outgoing transfer (same device, name and size, an id
    /// above the send's floor, not matched to another send; the oldest
    /// send takes the lowest id), then shows that transfer's state.
    /// A transfer that left the lists (Rayfish keeps an ended one for a
    /// minute) leaves the line as it last was.
    pub fn observe(&mut self, q: &FileQueues) {
        let mut claimed: BTreeSet<u64> = self.sends.iter().filter_map(|e| e.transfer).collect();
        for e in self.sends.iter_mut().rev() {
            let Some(size) = e.state.size() else { continue };
            if e.transfer.is_none() {
                let found = q
                    .transfers
                    .iter()
                    .filter(|t| {
                        t.outgoing
                            && t.id > e.floor
                            && t.size == size
                            && t.name == e.name
                            && t.peer.key.as_deref() == Some(e.device.as_str())
                            && !claimed.contains(&t.id)
                    })
                    .map(|t| t.id)
                    .min();
                if let Some(id) = found {
                    claimed.insert(id);
                    e.transfer = Some(id);
                }
            }
            let Some(t) = e
                .transfer
                .and_then(|id| q.transfers.iter().find(|t| t.id == id))
            else {
                continue;
            };
            e.state = match t.state {
                TransferState::Offered => {
                    let still_queued = q.queued.iter().any(|s| {
                        s.to.key.as_deref() == Some(e.device.as_str())
                            && s.name == e.name
                            && s.size == size
                    });
                    if matches!(e.state, SendState::Queued { .. }) && still_queued {
                        SendState::Queued { size }
                    } else {
                        SendState::Waiting { size }
                    }
                }
                TransferState::Transferring => SendState::Moving {
                    done: t.transferred,
                    size: t.size,
                },
                TransferState::Done => SendState::Sent,
                TransferState::Failed if self.canceled.contains(&t.id) => SendState::Canceled,
                TransferState::Failed => SendState::Failed(
                    t.error
                        .clone()
                        .unwrap_or_else(|| "Rayfish stopped it".to_owned()),
                ),
            };
        }
    }

    /// A Cancel of transfer `id` starts: refused while one runs for it.
    pub fn cancel_started(&mut self, id: u64) -> Result<(), String> {
        if !self.canceling.insert(id) {
            return Err("Nestwork is already canceling that file.".to_owned());
        }
        Ok(())
    }

    /// A Cancel of transfer `id` (`name` as listed) ended.
    pub fn cancel_finished(&mut self, id: u64, name: &str, result: Result<Canceled, String>) {
        self.canceling.remove(&id);
        match result {
            Ok(Canceled::Receive(done)) => self.receive_canceled(id, name, done),
            Ok(Canceled::Send { moving, .. }) => {
                self.canceled.insert(id);
                if moving
                    || self.sends.iter().any(|e| {
                        e.transfer == Some(id) && matches!(e.state, SendState::Moving { .. })
                    })
                {
                    self.canceled_moving.insert(id);
                }
                for e in self.sends.iter_mut().filter(|e| e.transfer == Some(id)) {
                    e.state = SendState::Canceled;
                }
            }
            Err(why) => self.push_result(format!("Could not cancel: {}", clean_message(&why))),
        }
    }

    /// F-3: what a Cancel of the receive `id` did.
    fn receive_canceled(&mut self, id: u64, name: &str, done: ReceiveCanceled) {
        let line = match done {
            ReceiveCanceled::Rejected { .. } => format!("Canceled {name}; it was not saved."),
            ReceiveCanceled::RejectFailed { why, .. } => format!(
                "Canceled {name}, but Nestwork could not reject it: {}. It waits under Waiting for you.",
                clean_message(&why)
            ),
            ReceiveCanceled::NotListed => {
                format!("Canceled {name}. Rayfish did not list it again, so it was not rejected.")
            }
            ReceiveCanceled::FinishedFirst => {
                self.push_result(format!("{name}: {FINISHED_FIRST}."));
                return;
            }
            ReceiveCanceled::Unknown => format!("Canceled {name}."),
        };
        self.canceled.insert(id);
        self.push_result(line);
    }

    /// Start an accept or reject of offer `id`: refused while one runs for
    /// it, or [`MAX_RUNNING_DECISIONS`] run. Errors are fixed texts.
    pub fn decision_started(&mut self, id: u64, what: Decision) -> Result<(), String> {
        if self.running.contains_key(&id) {
            return Err("Nestwork is already handling that file.".to_owned());
        }
        if self.running.len() >= MAX_RUNNING_DECISIONS {
            return Err(format!(
                "Nestwork handles {MAX_RUNNING_DECISIONS} files at a time; try again when one is done."
            ));
        }
        self.running.insert(id, what);
        Ok(())
    }

    /// An accept ended. `name`: the file's name as listed (cleaned);
    /// `folder`: the folder Nestwork asked Rayfish to save it in;
    /// `followed`: for a receive still running, whether the engine took it
    /// to mark it as downloaded when it is saved (None: not asked).
    pub fn accept_finished(
        &mut self,
        id: u64,
        name: &str,
        folder: &str,
        result: Result<Accepted, String>,
        followed: Option<bool>,
    ) {
        self.running.remove(&id);
        let mut line = match result {
            Ok(Accepted::Saved {
                path: Some(path),
                marked,
                ..
            }) => {
                let mut l = format!("Saved {name} to {path}");
                if marked == Some(false) {
                    l.push_str(". ");
                    l.push_str(NOT_MARKED);
                    l.push('.');
                }
                l
            }
            Ok(Accepted::Saved {
                path: None,
                message,
                ..
            }) => format!("Accepted {name}. Rayfish: {message}"),
            Ok(Accepted::Receiving) => format!(
                "Rayfish took {name} and is still receiving it into {}; see Transfers.",
                clean_text_max(folder, 400)
            ),
            Err(why) => format!("Could not accept {name}: {}", clean_message(&why)),
        };
        if followed == Some(false) {
            line.push_str(
                " It is not marked as downloaded when it arrives: the Nestwork engine does not answer.",
            );
        }
        self.push_result(line);
    }

    /// A reject (or, F-3, a Cancel of a queued offer) ended.
    pub fn reject_finished(&mut self, id: u64, name: &str, result: Result<String, String>) {
        let canceled = self.running.remove(&id) == Some(Decision::Cancel);
        let line = match result {
            Ok(_) if canceled => format!("Canceled {name}; it was not fetched."),
            Ok(_) => format!("Rejected {name}; it was not fetched."),
            Err(why) if canceled => format!("Could not cancel {name}: {}", clean_message(&why)),
            Err(why) => format!("Could not reject {name}: {}", clean_message(&why)),
        };
        self.push_result(line);
    }

    /// F-3: the Cancel of the queued offer `id` (a reject that marks it
    /// first, `nest_core::ray::receive::cancel_queued`) ended.
    pub fn offer_cancel_finished(
        &mut self,
        id: u64,
        name: &str,
        result: Result<ReceiveCanceled, String>,
    ) {
        let result = match result {
            Ok(ReceiveCanceled::RejectFailed { why, .. }) => Err(why),
            Ok(_) => Ok(String::new()),
            Err(why) => Err(why),
        };
        self.reject_finished(id, name, result);
    }

    fn push_result(&mut self, line: String) {
        self.results.push_front(line);
        self.results.truncate(MAX_RESULT_LINES);
    }

    /// The "Require approval" switch was set to `on` at `now`.
    pub fn approval_started(&mut self, on: bool, now: Instant) {
        self.approval_asked = Some((on, now));
        self.approval_error = None;
    }

    /// It ended: `engine` says whether the running engine took it (else the
    /// file was saved for the next engine start); an error is shown.
    pub fn approval_finished(&mut self, on: bool, result: Result<bool, String>) {
        match result {
            Ok(engine) => self.approval_saved = (!engine).then_some(on),
            Err(why) => {
                self.approval_asked = None;
                self.approval_error = Some(clean_message(&why));
            }
        }
    }

    /// The drop the page shows, if files wait to be sent.
    pub fn drop_view(&self) -> Option<DropView> {
        let s = self.staged.as_ref()?;
        let mut names: Vec<String> = s
            .paths
            .iter()
            .take(MAX_DROP_NAMES)
            .map(|p| local_name(p))
            .collect();
        let hidden = s.paths.len().saturating_sub(MAX_DROP_NAMES);
        if hidden > 0 {
            names.push(format!("and {hidden} more"));
        }
        let count = s.paths.len();
        Some(DropView {
            id: s.id,
            title: if count == 1 {
                "1 file ready to send".to_owned()
            } else {
                format!("{count} files ready to send")
            },
            names,
            left_out: (s.left_out > 0).then(|| {
                format!(
                    "{} more files were dropped; Nestwork sends at most {MAX_DROP_FILES} at once.",
                    s.left_out
                )
            }),
        })
    }

    /// The send lines, newest first.
    pub fn send_lines(&self) -> Vec<SendLine> {
        self.sends
            .iter()
            .map(|e| {
                let (state, status, percent) = match &e.state {
                    SendState::Sending => ("sending", "Sending…".to_owned(), None),
                    SendState::Waiting { .. } => (
                        "waiting",
                        format!("Waiting for {} to accept", e.device_name),
                        None,
                    ),
                    SendState::Queued { .. } => (
                        "queued",
                        format!("Queued: {} is offline", e.device_name),
                        None,
                    ),
                    SendState::Moving { done, size } => (
                        "moving",
                        format!("Sending {} of {}", format_size(*done), format_size(*size)),
                        percent(*done, *size),
                    ),
                    SendState::Sent => ("sent", "Sent".to_owned(), None),
                    SendState::Failed(why) => ("failed", format!("Not sent: {why}"), None),
                    SendState::Canceled
                        if e.transfer
                            .is_some_and(|id| self.canceled_moving.contains(&id)) =>
                    {
                        (
                            "canceled",
                            format!("Canceled. {} may still get it", e.device_name),
                            None,
                        )
                    }
                    SendState::Canceled => ("canceled", "Canceled".to_owned(), None),
                };
                let cancel = match e.state {
                    SendState::Waiting { .. }
                    | SendState::Queued { .. }
                    | SendState::Moving { .. } => e.transfer,
                    _ => None,
                };
                SendLine {
                    device: e.device.clone(),
                    state,
                    name: e.name.clone(),
                    status,
                    percent,
                    cancel,
                    canceling: cancel.is_some_and(|id| self.canceling.contains(&id)),
                }
            })
            .collect()
    }

    /// The Files page for `reading`; `folder` is where accepted files go
    /// (None: the home folder is unknown, accepting is off); `engine` and
    /// `now` give the receiving part (F-2).
    pub fn page(
        &self,
        reading: &FilesReading,
        folder: Option<&str>,
        engine: &EngineState,
        now: Instant,
    ) -> FilesView {
        let receive = match engine {
            EngineState::Reachable(v) => v.receive.as_ref(),
            _ => None,
        };
        let mut view = FilesView {
            notice: None,
            folder: match folder {
                Some(f) => format!("Files are saved in {}.", clean_text_max(f, 400)),
                None => "Nestwork cannot find your home folder, so it cannot accept files.".into(),
            },
            can_accept: folder.is_some(),
            approval: self.approval_view(engine, now),
            receiving: receiving_line(engine),
            waiting: Vec::new(),
            received: receive
                .map(|r| {
                    r.recent
                        .iter()
                        .map(|f| ReceivedView {
                            seq: f.seq,
                            name: f.name.clone(),
                            line: format!("From {}", f.from),
                            can_show: !f.path.is_empty(),
                            note: f.unmarked.then(|| NOT_MARKED.to_owned()),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            queued: Vec::new(),
            transfers: Vec::new(),
            results: self.results.iter().cloned().collect(),
            empty: None,
        };
        let queues = match reading {
            FilesReading::Read(q) => q,
            FilesReading::NotRead => {
                view.notice = Some(NOT_READ.to_owned());
                return view;
            }
            FilesReading::Failed(why) => {
                view.notice = Some(format!(
                    "Nestwork cannot read Rayfish's file lists: {}",
                    clean_message(why)
                ));
                return view;
            }
        };
        if queues.truncated {
            view.notice = Some(
                "Rayfish listed more files than Nestwork shows; the rest are left out.".into(),
            );
        }
        let queued = |id: u64| is_queued(engine, id);
        view.waiting = queues
            .waiting
            .iter()
            .filter(|f| !queued(f.id))
            .map(|f| WaitingView {
                id: f.id,
                name: f.name.clone(),
                from: f.from.label().to_owned(),
                size: format!("{} (as the sender says)", format_size(f.size)),
                busy: self.running.get(&f.id).map(|d| match d {
                    Decision::Accept => "Accepting…",
                    Decision::Reject => "Rejecting…",
                    Decision::Cancel => "Canceling…",
                }),
                note: receive.and_then(|r| r.note(f.id)).map(str::to_owned),
            })
            .collect();
        view.queued = queues
            .queued
            .iter()
            .map(|f| QueuedView {
                name: f.name.clone(),
                to: f.to.label().to_owned(),
                size: format_size(f.size),
            })
            .collect();
        view.transfers = queues
            .transfers
            .iter()
            .map(|t| {
                // Canceled here: Rayfish lists it failed ("receive
                // canceled" for a receive).
                let canceled = t.state == TransferState::Failed && self.canceled.contains(&t.id);
                let (state, label) = if canceled {
                    ("canceled", "Canceled")
                } else {
                    (t.state.label(), t.state.label())
                };
                TransferView {
                    name: t.name.clone(),
                    line: format!(
                        "{} {} · {} of {} · {label}",
                        if t.outgoing { "To" } else { "From" },
                        t.peer.label(),
                        format_size(t.transferred),
                        format_size(t.size),
                    ),
                    percent: percent(t.transferred, t.size),
                    state,
                    error: if canceled && self.canceled_moving.contains(&t.id) {
                        Some(format!("{} may still get it", t.peer.label()))
                    } else if canceled {
                        None
                    } else {
                        t.error.clone()
                    },
                    saved_to: t.saved_to.as_ref().map(|p| format!("Saved to {p}")),
                    cancel: t.can_cancel().then_some(t.id),
                    reject: None,
                    canceling: self.canceling.contains(&t.id),
                }
            })
            .collect();
        // F-3: offers the engine saves as soon as a slot is free.
        view.transfers
            .extend(
                queues
                    .waiting
                    .iter()
                    .filter(|f| queued(f.id))
                    .map(|f| TransferView {
                        name: f.name.clone(),
                        line: format!("From {} · {} · Queued", f.from.label(), format_size(f.size)),
                        percent: None,
                        state: "queued",
                        error: None,
                        saved_to: None,
                        cancel: None,
                        reject: Some(f.id),
                        canceling: self.running.contains_key(&f.id),
                    }),
            );
        if view.waiting.is_empty()
            && view.queued.is_empty()
            && view.transfers.is_empty()
            && view.received.is_empty()
        {
            view.empty = Some("No files yet.".to_owned());
        }
        view
    }

    /// The switch: the state asked for while the engine does not show it
    /// yet (at most [`APPROVAL_PENDING_FOR`]), else the engine's, else what
    /// was saved without one (off by default).
    fn approval_view(&self, engine: &EngineState, now: Instant) -> ApprovalView {
        let receive = match engine {
            EngineState::Reachable(v) => v.receive.as_ref(),
            _ => None,
        };
        let shown = receive.map(|r| r.require_approval);
        let asked = self
            .approval_asked
            .filter(|(on, at)| {
                Some(*on) != shown && now.saturating_duration_since(*at) < APPROVAL_PENDING_FOR
            })
            .map(|(on, _)| on);
        let on = asked.or(shown).or(self.approval_saved).unwrap_or(false);
        ApprovalView {
            on,
            note: if on {
                "Files wait until you accept them.".to_owned()
            } else {
                "Files from devices on your networks are saved as they arrive.".to_owned()
            },
            error: self
                .approval_error
                .clone()
                .or_else(|| receive.and_then(|r| r.settings_error.clone())),
        }
    }
}

/// The engine's receiving view while it saves files on its own (F-3: its
/// queued offers count only then).
fn engine_receive(engine: &EngineState) -> Option<&ReceiveView> {
    match engine {
        EngineState::Reachable(v) => v.receive.as_deref(),
        _ => None,
    }
}

/// F-3: whether the engine holds offer `id` only for a free receive slot
/// (listed as `Queued` under Transfers, not as a question).
pub fn is_queued(engine: &EngineState, id: u64) -> bool {
    queued_in(engine_receive(engine), id)
}

/// F-3: whether the engine's receiving `receive` (as the window last read
/// it) holds offer `id` only for a free slot: [`is_queued`] on the view the
/// app keeps.
pub fn queued_in(receive: Option<&ReceiveView>, id: u64) -> bool {
    receive.is_some_and(|r| !r.require_approval && r.is_queued(id))
}

/// F-3: what a click on offer `id` does: Reject on a queued offer is its
/// Cancel (the page shows it under Transfers with Cancel, which reaches
/// the app as a reject of the offer).
pub fn decision_for(asked: Decision, receive: Option<&ReceiveView>, id: u64) -> Decision {
    match asked {
        Decision::Reject if queued_in(receive, id) => Decision::Cancel,
        other => other,
    }
}

/// Offers waiting for this computer's answer (0 unless read): what the
/// `Files` badge and the menu count. F-3: offers the engine only queues
/// are not counted.
pub fn waiting_count(reading: &FilesReading, engine: &EngineState) -> usize {
    reading.queues().map_or(0, |q| {
        q.waiting
            .iter()
            .filter(|f| !is_queued(engine, f.id))
            .count()
    })
}

/// Whether files arrive on their own now, when not plainly so: the engine
/// is not running, does not accept on its own, or is paused (standby, …).
fn receiving_line(engine: &EngineState) -> Option<String> {
    match engine {
        EngineState::Reachable(v) => match &v.receive {
            Some(r) if r.require_approval => None,
            Some(r) => r
                .paused
                .as_ref()
                .map(|p| format!("Not saving files on their own now: {p}.")),
            None => Some(
                "This Nestwork engine does not save files on its own; restart it to update it."
                    .to_owned(),
            ),
        },
        EngineState::Unreachable { .. } => Some(
            "Files wait until you accept them: the Nestwork engine does not answer.".to_owned(),
        ),
        EngineState::Unknown => None,
    }
}

fn percent(done: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    Some(((done.min(total) as u128 * 100) / total as u128) as u8)
}

/// The offer `id`, if the last reading lists it as waiting: what accept
/// and reject may name. Errors are fixed texts.
pub fn waiting_target(reading: &FilesReading, id: u64) -> Result<String, String> {
    let q: &FileQueues = reading
        .queues()
        .ok_or_else(|| "Nestwork has no reading of Rayfish's file lists now.".to_owned())?;
    q.waiting_file(id)
        .map(|f| f.name.clone())
        .ok_or_else(|| "That file is not waiting for you (any more).".to_owned())
}

/// Transfer `id`, if the last reading lists it as a send from here that is
/// offered or moving, or (F-3) a receive that is moving: what Cancel may
/// name. Returns its name as listed. Errors are fixed texts.
pub fn cancel_target(reading: &FilesReading, id: u64) -> Result<String, String> {
    let q: &FileQueues = reading
        .queues()
        .ok_or_else(|| "Nestwork has no reading of Rayfish's file lists now.".to_owned())?;
    q.transfers
        .iter()
        .find(|t| t.id == id && t.can_cancel())
        .map(|t| t.name.clone())
        .ok_or_else(|| "That file is not being sent or received (any more).".to_owned())
}

/// The received file `seq` of the engine's view, checked for "Show in
/// folder": its exact path names a regular file (not a link, not a
/// reparse point) directly inside `folder` (the user's Downloads). Reads
/// the file's metadata (blocking). Errors are fixed texts.
pub fn reveal_target(
    receive: Option<&ReceiveView>,
    seq: u64,
    folder: &Path,
) -> Result<PathBuf, String> {
    let gone = || "That file is no longer in your Downloads folder.".to_owned();
    let f = receive
        .and_then(|r| r.recent.iter().find(|f| f.seq == seq))
        .ok_or_else(|| "That file is not in the list (any more).".to_owned())?;
    if f.path.is_empty() {
        return Err(gone());
    }
    let path = PathBuf::from(&f.path);
    if !path.is_absolute() || path.parent() != Some(folder) {
        return Err(gone());
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|_| gone())?;
    if !meta.is_file() || meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(gone());
    }
    Ok(path)
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Where a drop landed, in the page's CSS pixels. Tauri hands over
/// wry's position unconverted: on macOS in view points, flipped to a top
/// origin (wry-0.57.4 src/wkwebview/drag_drop.rs:121); on Windows in client
/// pixels (src/webview2/drag_drop.rs:340-347), so divided by the window's
/// scale factor. Rounded down; a scale below 0.5 counts as 1.
pub fn drop_point(platform: Platform, x: f64, y: f64, scale: f64) -> (i32, i32) {
    let scale = if scale.is_finite() && scale >= 0.5 {
        scale
    } else {
        1.0
    };
    let (x, y) = match platform {
        Platform::Mac => (x, y),
        Platform::Windows => (x / scale, y / scale),
    };
    let clamp = |v: f64| {
        if v.is_finite() {
            v.floor().clamp(-1.0e6, 1.0e6) as i32
        } else {
            -1
        }
    };
    (clamp(x), clamp(y))
}

// ---------------------------------------------------------------------------
// What the page gets

/// Files dropped on the window, not sent yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DropView {
    /// What the page sends back with Send or Clear.
    pub id: u64,
    pub title: String,
    /// Their names (cleaned), at most [`MAX_DROP_NAMES`] and an "and N more".
    pub names: Vec<String>,
    pub left_out: Option<String>,
}

/// One file of a send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SendLine {
    /// The device key it went to (the page shows a device's own lines).
    pub device: String,
    /// "sending", "waiting", "queued", "moving", "sent", "failed" or
    /// "canceled".
    pub state: &'static str,
    /// The file's name (cleaned).
    pub name: String,
    /// "Sent", "Waiting for desktop to accept", "Queued: desktop is
    /// offline", "Not sent: …".
    pub status: String,
    /// Progress while it moves.
    pub percent: Option<u8>,
    /// The transfer id Cancel sends, while it can be canceled.
    pub cancel: Option<u64>,
    /// A Cancel runs.
    pub canceling: bool,
}

/// The "Require approval" switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalView {
    pub on: bool,
    /// One short line under it.
    pub note: String,
    /// Why the last click failed, or what is wrong with the settings file.
    pub error: Option<String>,
}

/// One received file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReceivedView {
    /// What "Show in folder" sends.
    pub seq: u64,
    pub name: String,
    /// "From desktop".
    pub line: String,
    /// "Show in folder" works (the exact path is known).
    pub can_show: bool,
    /// Shown in red: [`NOT_MARKED`] when marking it failed.
    pub note: Option<String>,
}

/// A received file Nestwork could not mark as downloaded from the network
/// (Gatekeeper and SmartScreen do not ask before it runs).
pub const NOT_MARKED: &str = "Not marked as downloaded";

/// The Files page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilesView {
    /// A line about the reading (not read, failed, cut).
    pub notice: Option<String>,
    /// Where accepted files go.
    pub folder: String,
    /// The Accept buttons work (the folder is known).
    pub can_accept: bool,
    pub approval: ApprovalView,
    /// Why files do not arrive on their own now, when they would otherwise.
    pub receiving: Option<String>,
    pub waiting: Vec<WaitingView>,
    /// Files received into Downloads, newest first (from the engine).
    pub received: Vec<ReceivedView>,
    pub queued: Vec<QueuedView>,
    pub transfers: Vec<TransferView>,
    /// What the last accepts and rejects did, newest first.
    pub results: Vec<String>,
    /// Shown when there is nothing to list.
    pub empty: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitingView {
    /// What Accept and Reject send.
    pub id: u64,
    pub name: String,
    pub from: String,
    pub size: String,
    /// "Accepting…" / "Rejecting…" while one runs (buttons off).
    pub busy: Option<&'static str>,
    /// Why the engine did not save it on its own (F-2), if it says.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueuedView {
    pub name: String,
    pub to: String,
    pub size: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferView {
    pub name: String,
    /// "From desktop · 1.0 MiB of 3.0 MiB · transferring".
    pub line: String,
    /// Progress, when the size is known.
    pub percent: Option<u8>,
    /// Rayfish's state ("offered", "transferring", "done", "failed"), or
    /// "canceled" (canceled here), or (F-3) "queued" (an offer the engine
    /// saves when a slot frees).
    pub state: &'static str,
    pub error: Option<String>,
    /// "Saved to <path>", where Rayfish says it saved a received file.
    pub saved_to: Option<String>,
    /// The transfer id Cancel sends: a send from here that is offered or
    /// moving, or (F-3) a receive that is moving.
    pub cancel: Option<u64>,
    /// F-3: the offer id Cancel rejects, for a queued offer.
    pub reject: Option<u64>,
    /// A Cancel runs.
    pub canceling: bool,
}

#[cfg(test)]
mod tests;
