//! The main window's files (slice F-1): the Files page (files waiting for
//! this computer with Accept / Reject, sends queued for an offline machine,
//! transfers) and a device's "Send files" area. nest-app's
//! `commands/main_window.rs` wires these to Tauri; every decision is here.
//!
//! Boundaries:
//! - **Paths never come from the page.** Files dropped on the window arrive
//!   through Tauri's native drag-and-drop event, in Rust; they are kept here
//!   ([`FileActions::stage`]) and the page sees only their names, counted
//!   and cleaned. The page sends back a drop number and a device key; the
//!   paths are taken from here ([`FileActions::take_staged`]).
//! - **Accept and reject send only an id the last reading lists as
//!   waiting** ([`waiting_target`]); `RayAdmin` checks again against a fresh
//!   `ListFiles` before it sends.
//! - File names and machine names are peer text: cleaned in
//!   `nest_core::ray::transfer`, cleaned again here when they are local
//!   names, and inserted by the page with `textContent` only.
//! - Nothing here logs a file name or content.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nest_core::ray::model::{clean_message, clean_text_max};
use nest_core::ray::transfer::{
    Accepted, FileQueues, MAX_SHOWN_NAME_CHARS, SentFile, TransferState, format_size,
};
use serde::Serialize;

use crate::view::FilesReading;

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

/// What the Files page says when Rayfish's lists were not read yet.
pub const NOT_READ: &str = "Reading Rayfish's file lists…";

/// Files dropped on the window, waiting for a Send click.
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
    state: SendState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SendState {
    Sending,
    Offered { size: u64 },
    Queued { size: u64 },
    Failed(String),
}

/// An accept or reject of one offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Reject,
}

/// The window's file actions: the staged drop, the sends it started, the
/// accepts and rejects running, and what the last ones said.
#[derive(Debug, Default)]
pub struct FileActions {
    staged: Option<Staged>,
    next_drop: u64,
    sends: VecDeque<SendEntry>,
    next_ticket: u64,
    running: HashMap<u64, Decision>,
    results: VecDeque<String>,
    folder_shown: Option<Instant>,
}

/// A ticket for one file of a send ([`FileActions::send_started`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendTicket(u64);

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

    /// Whether a "Show Downloads folder" click at `now` opens the folder:
    /// not within [`SHOW_FOLDER_REPEAT`] of the last one that did.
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
    /// `path` gives the name shown (its last component, cleaned).
    pub fn send_started(
        &mut self,
        device: &str,
        device_name: &str,
        path: &std::path::Path,
    ) -> SendTicket {
        self.next_ticket += 1;
        let name = path
            .file_name()
            .map(|n| clean_text_max(&n.to_string_lossy(), MAX_SHOWN_NAME_CHARS))
            .unwrap_or_else(|| "(no name)".to_owned());
        self.sends.push_front(SendEntry {
            ticket: self.next_ticket,
            device: device.to_owned(),
            device_name: device_name.to_owned(),
            name,
            state: SendState::Sending,
        });
        self.sends.truncate(MAX_SEND_LINES);
        SendTicket(self.next_ticket)
    }

    /// The send `ticket` ended: what Rayfish said, or why it failed (text
    /// already cleaned by the caller, or cleaned here).
    pub fn send_finished(&mut self, ticket: SendTicket, result: Result<SentFile, String>) {
        let Some(e) = self.sends.iter_mut().find(|e| e.ticket == ticket.0) else {
            return;
        };
        e.state = match result {
            // Rayfish answers `queued …` when the machine has no live link
            // (rf:src/daemon/file_service.rs:1352-1362).
            Ok(sent) if sent.message.starts_with("queued ") => {
                SendState::Queued { size: sent.size }
            }
            Ok(sent) => SendState::Offered { size: sent.size },
            Err(why) => SendState::Failed(clean_message(&why)),
        };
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
    /// `folder`: the folder Nestwork asked Rayfish to save it in.
    pub fn accept_finished(
        &mut self,
        id: u64,
        name: &str,
        folder: &str,
        result: Result<Accepted, String>,
    ) {
        self.running.remove(&id);
        let line = match result {
            Ok(Accepted::Saved {
                path: Some(path), ..
            }) => format!("Saved {name} to {path}"),
            Ok(Accepted::Saved {
                path: None,
                message,
            }) => format!("Accepted {name}. Rayfish: {message}"),
            Ok(Accepted::Receiving) => format!(
                "Rayfish took {name} and is still receiving it into {}; see Transfers.",
                clean_text_max(folder, 400)
            ),
            Err(why) => format!("Could not accept {name}: {}", clean_message(&why)),
        };
        self.push_result(line);
    }

    /// A reject ended.
    pub fn reject_finished(&mut self, id: u64, name: &str, result: Result<String, String>) {
        self.running.remove(&id);
        let line = match result {
            Ok(_) => format!("Rejected {name}; it was not fetched."),
            Err(why) => format!("Could not reject {name}: {}", clean_message(&why)),
        };
        self.push_result(line);
    }

    fn push_result(&mut self, line: String) {
        self.results.push_front(line);
        self.results.truncate(MAX_RESULT_LINES);
    }

    /// The drop the page shows, if files wait to be sent.
    pub fn drop_view(&self) -> Option<DropView> {
        let s = self.staged.as_ref()?;
        let mut names: Vec<String> = s
            .paths
            .iter()
            .take(MAX_DROP_NAMES)
            .map(|p| {
                p.file_name()
                    .map(|n| clean_text_max(&n.to_string_lossy(), MAX_SHOWN_NAME_CHARS))
                    .unwrap_or_else(|| "(no name)".to_owned())
            })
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
                let (state, text) = match &e.state {
                    SendState::Sending => ("sending", format!("Sending {}…", e.name)),
                    SendState::Offered { size } => (
                        "sent",
                        format!(
                            "{} ({}) offered to {}. It waits there: on {}, open Nestwork, \
                             go to Files and click Accept. (If {} accepts files from this \
                             device on its own, it is already saved there.)",
                            e.name,
                            format_size(*size),
                            e.device_name,
                            e.device_name,
                            e.device_name
                        ),
                    ),
                    SendState::Queued { size } => (
                        "sent",
                        format!(
                            "{} ({}) queued for {}; Rayfish offers it when {} comes online.",
                            e.name,
                            format_size(*size),
                            e.device_name,
                            e.device_name
                        ),
                    ),
                    SendState::Failed(why) => ("failed", format!("{} was not sent: {why}", e.name)),
                };
                SendLine {
                    device: e.device.clone(),
                    state,
                    text,
                }
            })
            .collect()
    }

    /// The Files page for `reading`; `folder` is where accepted files go
    /// (None: the home folder is unknown, accepting is off).
    pub fn page(&self, reading: &FilesReading, folder: Option<&str>) -> FilesView {
        let mut view = FilesView {
            notice: None,
            folder: match folder {
                Some(f) => format!(
                    "Accepted files are saved in {} (Rayfish creates the folder if it is missing).",
                    clean_text_max(f, 400)
                ),
                None => "Nestwork cannot find your home folder, so it cannot accept files.".into(),
            },
            can_accept: folder.is_some(),
            waiting: Vec::new(),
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
        view.waiting = queues
            .waiting
            .iter()
            .map(|f| WaitingView {
                id: f.id,
                name: f.name.clone(),
                from: f.from.label().to_owned(),
                size: format!("{} (as the sender says)", format_size(f.size)),
                busy: self.running.get(&f.id).map(|d| match d {
                    Decision::Accept => "Accepting…",
                    Decision::Reject => "Rejecting…",
                }),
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
            .map(|t| TransferView {
                name: t.name.clone(),
                line: format!(
                    "{} {} · {} of {} · {}",
                    if t.outgoing { "To" } else { "From" },
                    t.peer.label(),
                    format_size(t.transferred),
                    format_size(t.size),
                    t.state.label()
                ),
                percent: percent(t.transferred, t.size),
                state: t.state,
                error: t.error.clone(),
                saved_to: t.saved_to.as_ref().map(|p| format!("Saved to {p}")),
            })
            .collect();
        if view.waiting.is_empty() && view.queued.is_empty() && view.transfers.is_empty() {
            view.empty = Some(
                "No files waiting for you, queued or moving. To send files, open a device and drop them on this window."
                    .to_owned(),
            );
        }
        view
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
    /// "sending", "sent" or "failed".
    pub state: &'static str,
    pub text: String,
}

/// The Files page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilesView {
    /// A line about the reading (not read, failed, cut).
    pub notice: Option<String>,
    /// Where accepted files go.
    pub folder: String,
    /// The Accept buttons work (the folder is known).
    pub can_accept: bool,
    pub waiting: Vec<WaitingView>,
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
    pub state: TransferState,
    pub error: Option<String>,
    /// "Saved to <path>", where Rayfish says it saved a received file.
    pub saved_to: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use nest_core::ray::transfer::{FilePeer, IncomingFile, QueuedSend, Transfer};

    fn peer(name: &str) -> FilePeer {
        FilePeer {
            id: "0123456789".into(),
            key: None,
            name: Some(name.into()),
        }
    }

    fn queues() -> FileQueues {
        FileQueues {
            waiting: vec![IncomingFile {
                id: 7,
                from: peer("desktop"),
                name: "photo.jpg".into(),
                size: 2048,
                own_device: false,
            }],
            queued: vec![QueuedSend {
                id: 9,
                to: peer("laptop"),
                name: "notes.txt".into(),
                size: 12,
            }],
            transfers: vec![Transfer {
                id: 3,
                outgoing: false,
                peer: peer("desktop"),
                name: "a.bin".into(),
                size: 4096,
                transferred: 1024,
                state: TransferState::Transferring,
                error: None,
                saved_to: None,
            }],
            truncated: false,
        }
    }

    #[test]
    fn a_drop_keeps_its_paths_in_rust_and_shows_clean_names() {
        let mut a = FileActions::new();
        assert_eq!(a.stage(Vec::new()), None);
        let paths: Vec<PathBuf> = (0..MAX_DROP_FILES + 3)
            .map(|i| PathBuf::from(format!("/tmp/f{i}\u{1b}.txt")))
            .collect();
        let id = a.stage(paths.clone()).unwrap();
        let v = a.drop_view().unwrap();
        assert_eq!(v.id, id);
        assert_eq!(v.title, format!("{MAX_DROP_FILES} files ready to send"));
        assert_eq!(v.names[0], "f0?.txt");
        assert_eq!(v.names.len(), MAX_DROP_NAMES + 1);
        assert_eq!(
            v.names.last().unwrap(),
            &format!("and {} more", MAX_DROP_FILES - MAX_DROP_NAMES)
        );
        assert!(v.left_out.unwrap().starts_with("3 more files"));
        // Another number is refused; the right one gives the paths once.
        assert!(a.take_staged(id + 1).is_err());
        assert_eq!(a.take_staged(id).unwrap(), paths[..MAX_DROP_FILES]);
        assert!(a.take_staged(id).is_err());
        assert_eq!(a.drop_view(), None);
    }

    #[test]
    fn a_new_drop_replaces_the_old_and_clear_needs_its_number() {
        let mut a = FileActions::new();
        let first = a.stage(vec![PathBuf::from("/a")]).unwrap();
        let second = a.stage(vec![PathBuf::from("/b")]).unwrap();
        assert!(a.take_staged(first).is_err());
        a.clear_staged(first);
        assert_eq!(a.drop_view().unwrap().id, second);
        a.clear_staged(second);
        assert_eq!(a.drop_view(), None);
    }

    #[test]
    fn closing_the_window_forgets_the_drop_but_not_the_sends() {
        let mut a = FileActions::new();
        let t = a.send_started("k", "desktop", std::path::Path::new("/a.txt"));
        let drop = a.stage(vec![PathBuf::from("/b.txt")]).unwrap();
        a.window_closed();
        assert_eq!(a.drop_view(), None);
        assert!(a.take_staged(drop).is_err());
        a.send_finished(t, Err("Rayfish: unknown peer".into()));
        assert_eq!(a.send_lines().len(), 1);
    }

    #[test]
    fn show_folder_ignores_a_quick_second_click() {
        let mut a = FileActions::new();
        let t0 = Instant::now();
        assert!(a.show_folder(t0));
        assert!(!a.show_folder(t0 + Duration::from_millis(500)));
        assert!(!a.show_folder(t0 + SHOW_FOLDER_REPEAT - Duration::from_millis(1)));
        assert!(a.show_folder(t0 + SHOW_FOLDER_REPEAT));
        assert!(!a.show_folder(t0 + SHOW_FOLDER_REPEAT + Duration::from_millis(1)));
    }

    #[test]
    fn send_lines_say_what_rayfish_did() {
        let mut a = FileActions::new();
        let key = "ab".repeat(32);
        let t1 = a.send_started(&key, "desktop", std::path::Path::new("/x/a.txt"));
        let t2 = a.send_started(&key, "desktop", std::path::Path::new("/x/b.txt"));
        let t3 = a.send_started(&key, "desktop", std::path::Path::new("/x/c.txt"));
        assert_eq!(a.send_lines()[2].text, "Sending a.txt…");
        let sent = |message: &str| SentFile {
            name: "x".into(),
            size: 5,
            message: message.into(),
        };
        a.send_finished(t1, Ok(sent("sending a.txt (5 B) to abab")));
        a.send_finished(t2, Ok(sent("queued b.txt (5 B) for abab; …")));
        a.send_finished(t3, Err("Rayfish: unknown peer\u{7}".into()));
        let lines = a.send_lines();
        assert_eq!(
            lines[2].text,
            "a.txt (5 B) offered to desktop. It waits there: on desktop, open Nestwork, \
             go to Files and click Accept. (If desktop accepts files from this device on its \
             own, it is already saved there.)"
        );
        assert_eq!(lines[2].state, "sent");
        assert!(
            lines[1].text.contains("queued for desktop"),
            "{}",
            lines[1].text
        );
        assert_eq!(lines[0].state, "failed");
        assert_eq!(lines[0].text, "c.txt was not sent: Rayfish: unknown peer?");
        assert!(lines.iter().all(|l| l.device == key));
    }

    #[test]
    fn send_lines_are_capped() {
        let mut a = FileActions::new();
        for _ in 0..MAX_SEND_LINES + 5 {
            a.send_started("k", "d", std::path::Path::new("/f"));
        }
        assert_eq!(a.send_lines().len(), MAX_SEND_LINES);
    }

    #[test]
    fn decisions_are_one_per_file_and_limited() {
        let mut a = FileActions::new();
        a.decision_started(1, Decision::Accept).unwrap();
        assert!(a.decision_started(1, Decision::Reject).is_err());
        for id in 2..=MAX_RUNNING_DECISIONS as u64 {
            a.decision_started(id, Decision::Reject).unwrap();
        }
        assert!(a.decision_started(99, Decision::Accept).is_err());
        a.accept_finished(
            1,
            "photo.jpg",
            "/home/u/Downloads",
            Ok(Accepted::Saved {
                path: Some("/home/u/Downloads/photo.jpg".into()),
                message: "saved to /home/u/Downloads/photo.jpg".into(),
            }),
        );
        a.decision_started(99, Decision::Accept).unwrap();
        a.accept_finished(99, "big.iso", "/home/u/Downloads", Ok(Accepted::Receiving));
        a.reject_finished(2, "spam.txt", Ok("declined".into()));
        a.reject_finished(3, "x", Err("Rayfish: no pending file with id 3".into()));
        let page = a.page(&FilesReading::Read(queues()), Some("/home/u/Downloads"));
        assert_eq!(
            page.results,
            [
                "Could not reject x: Rayfish: no pending file with id 3",
                "Rejected spam.txt; it was not fetched.",
                "Rayfish took big.iso and is still receiving it into /home/u/Downloads; see Transfers.",
                "Saved photo.jpg to /home/u/Downloads/photo.jpg",
            ]
        );
    }

    #[test]
    fn the_page_lists_what_rayfish_listed() {
        let mut a = FileActions::new();
        a.decision_started(7, Decision::Accept).unwrap();
        let page = a.page(&FilesReading::Read(queues()), Some("/home/u/Downloads"));
        assert_eq!(page.notice, None);
        assert!(page.can_accept);
        assert!(page.folder.contains("/home/u/Downloads"));
        let w = &page.waiting[0];
        assert_eq!(
            (w.id, w.name.as_str(), w.from.as_str()),
            (7, "photo.jpg", "desktop")
        );
        assert_eq!(w.size, "2.0 KiB (as the sender says)");
        assert_eq!(w.busy, Some("Accepting…"));
        assert_eq!(page.queued[0].to, "laptop");
        let t = &page.transfers[0];
        assert_eq!(t.line, "From desktop · 1.0 KiB of 4.0 KiB · transferring");
        assert_eq!(t.percent, Some(25));
        assert_eq!(page.empty, None);
    }

    #[test]
    fn the_page_says_when_it_cannot_list() {
        let a = FileActions::new();
        let page = a.page(&FilesReading::NotRead, None);
        assert_eq!(page.notice.as_deref(), Some(NOT_READ));
        assert!(!page.can_accept);
        let page = a.page(
            &FilesReading::Failed("Rayfish is not running\n".into()),
            None,
        );
        assert_eq!(
            page.notice.as_deref(),
            Some("Nestwork cannot read Rayfish's file lists: Rayfish is not running?")
        );
        let page = a.page(&FilesReading::Read(FileQueues::default()), Some("/d"));
        assert!(page.empty.is_some());
    }

    #[test]
    fn only_listed_offers_may_be_decided() {
        let r = FilesReading::Read(queues());
        assert_eq!(waiting_target(&r, 7).unwrap(), "photo.jpg");
        assert!(
            waiting_target(&r, 9).is_err(),
            "a queued send is not an offer"
        );
        assert!(waiting_target(&FilesReading::NotRead, 7).is_err());
    }

    #[test]
    fn percent_is_bounded() {
        assert_eq!(percent(0, 0), None);
        assert_eq!(percent(5, 4), Some(100));
        assert_eq!(percent(u64::MAX, u64::MAX), Some(100));
    }
}
