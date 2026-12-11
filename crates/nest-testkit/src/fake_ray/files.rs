//! The fake's file sharing (slice F-1): `ListFiles`, the per-OS sends
//! (`SendFileFd` on Unix, `SendFileBegin` + `SendFileChunk`s on Windows),
//! `AcceptFile`, `RejectFile` and (F-2) `CancelTransfer` (F-3: also of a
//! receive), checked and answered like Rayfish v0.5.21.
//! Every rule cites its Rayfish source line; texts are Rayfish's.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ray_proto::ipc::{
    IpcMessage, OutboxFileInfo, PendingFileInfo, TransferFileInfo, TransferFileState,
};

use super::{FakeStatus, Reply, err, short_hex};

/// Rayfish's refusal of a client's internal frame
/// (rf:src/daemon/mesh/bootstrap.rs:1726-1734, 953-955, 1850-1852).
pub const INTERNAL_FILE_FRAME: &str =
    "internal file-transfer frame is not accepted at the IPC boundary";

/// Windows: largest in-band chunk (rf:src/daemon/mesh/bootstrap.rs:1893, 1917).
#[cfg(windows)]
pub const MAX_CHUNK: usize = 256 * 1024;

/// Windows: largest in-band upload (rf:src/daemon/mesh/bootstrap.rs:1712).
#[cfg(windows)]
pub const MAX_UPLOAD: u64 = 4 * 1024 * 1024 * 1024;

/// How long the Windows service waits for each chunk
/// (rf:src/daemon/mesh/bootstrap.rs:1913-1915).
#[cfg(windows)]
pub const CHUNK_WAIT: Duration = Duration::from_secs(30);

/// One offer waiting on the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeIncoming {
    pub id: u64,
    /// Sender seed (its short id is what Rayfish lists).
    pub from_seed: u8,
    pub filename: String,
    pub size: u64,
}

/// One file the fake received for sending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeSent {
    /// The peer as the client named it.
    pub peer: String,
    /// The full id it resolved to.
    pub resolved: String,
    /// The name Rayfish keeps (last component).
    pub filename: String,
    pub data: Vec<u8>,
}

/// One accept the fake answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeAccept {
    pub id: u64,
    pub output: Option<String>,
}

/// One transfer row (Rayfish's `TransferFileInfo`, which is not `Clone`).
#[derive(Debug)]
pub(super) struct FakeTransfer {
    id: u64,
    outgoing: bool,
    peer: String,
    filename: String,
    size: u64,
    transferred: u64,
    state: TransferFileState,
    destination: Option<String>,
    /// A receive answered after a delay: listed `Done` (all bytes, its
    /// destination) from then on, `Transferring` before.
    done_at: Option<(Instant, String)>,
    /// Rayfish's reason for a failed one.
    error: Option<String>,
    /// F-3: a receive's offer (returned to the queue when it is canceled)
    /// and the flag its delayed accept reply reads.
    receive: Option<(FakeIncoming, Arc<AtomicBool>)>,
}

impl FakeTransfer {
    /// The row as listed at `now`.
    fn at(&self, now: Instant) -> (TransferFileState, u64, Option<String>) {
        if let Some((when, dest)) = &self.done_at
            && now >= *when
        {
            return (TransferFileState::Done, self.size, Some(dest.clone()));
        }
        // ray-proto's state is neither Clone nor Copy: rebuild it.
        #[allow(clippy::needless_match)]
        let state = match self.state {
            TransferFileState::Offered => TransferFileState::Offered,
            TransferFileState::Transferring => TransferFileState::Transferring,
            TransferFileState::Done => TransferFileState::Done,
            TransferFileState::Failed => TransferFileState::Failed,
        };
        (state, self.transferred, self.destination.clone())
    }

    /// F-3: a receive whose fetch still runs at `now` (Rayfish keeps its
    /// cancel token in `receives` until the task ends,
    /// rf:src/daemon/file_service/receive.rs:261-265, 287).
    fn receiving(&self, now: Instant) -> bool {
        self.receive.is_some()
            && matches!(self.state, TransferFileState::Transferring)
            && self.done_at.as_ref().is_some_and(|(when, _)| now < *when)
    }
}

#[derive(Debug, Default)]
pub(super) struct FakeFiles {
    pub(super) pending: Vec<FakeIncoming>,
    /// Queued sends: id, peer, name, size, and the id of their transfer row
    /// (Rayfish registers it when it queues, rf:src/daemon/file_service.rs:1311-1313).
    pub(super) outbox: Vec<(u64, String, String, u64, u64)>,
    pub(super) transfers: Vec<FakeTransfer>,
    pub(super) sent: Vec<FakeSent>,
    pub(super) accepts: Vec<FakeAccept>,
    pub(super) next_id: u64,
    /// Answer accepts after this long (the receive runs meanwhile).
    pub(super) accept_delay: Duration,
    /// Write each accepted file (zeros, its size up to 1 MiB) where the
    /// reply says it was saved, creating the folder, as Rayfish does
    /// (rf:src/daemon/file_service/receive_dest.rs:136-142).
    pub(super) accept_writes: bool,
    /// Every `CancelTransfer` id the fake answered.
    pub(super) cancels: Vec<u64>,
    /// F-3: offers of canceled receives and when they are queued again.
    pub(super) returning: Vec<(Instant, FakeIncoming)>,
    /// F-3: how long after a receive's cancel its offer is queued again
    /// (Rayfish answers the cancel at once; the receive task then ends and
    /// its guard puts the offer back, rf:src/daemon/file_service.rs:330-354).
    pub(super) return_delay: Duration,
}

/// `format_size` (rf:src/cli/files.rs:521-523, humansize BINARY) for the
/// small sizes tests use.
fn size_text(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.2} KiB", bytes as f64 / 1024.0)
    }
}

impl FakeFiles {
    /// F-3: queue again the offers of canceled receives that are due (at
    /// the end of the queue, rf:src/daemon/file_service.rs:346).
    pub(super) fn settle(&mut self) {
        let now = Instant::now();
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.returning)
            .into_iter()
            .partition(|(at, _)| *at <= now);
        self.returning = later;
        self.pending.extend(due.into_iter().map(|(_, f)| f));
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        1000 + self.next_id
    }

    /// `ListFiles` (rf:src/daemon/file_service.rs:1750-1804).
    pub(super) fn list(&self) -> IpcMessage {
        IpcMessage::FileList {
            files: self
                .pending
                .iter()
                .map(|f| PendingFileInfo {
                    id: f.id,
                    from: short_hex(f.from_seed),
                    filename: f.filename.clone(),
                    size: f.size,
                    mime_type: "application/octet-stream".into(),
                    own_device: false,
                })
                .collect(),
            outbox: self
                .outbox
                .iter()
                .map(|(id, peer, filename, size, _)| OutboxFileInfo {
                    id: *id,
                    peer: peer.clone(),
                    filename: filename.clone(),
                    size: *size,
                })
                .collect(),
            transfers: self
                .transfers
                .iter()
                .map(|t| {
                    let (state, transferred, destination) = t.at(Instant::now());
                    TransferFileInfo {
                        error: t.error.clone(),
                        id: t.id,
                        outgoing: t.outgoing,
                        peer: t.peer.clone(),
                        filename: t.filename.clone(),
                        size: t.size,
                        transferred,
                        state,
                        destination: destination.map(Into::into),
                    }
                })
                .collect(),
        }
    }

    /// `send_file_named` / `send_file_fd` after the bytes arrived
    /// (rf:src/daemon/file_service.rs:1180-1286, 1288-1364): keep the last
    /// name component, resolve the peer flexibly, queue the offer, answer.
    /// The fake has no live links: a peer the roster shows `Active` gets
    /// "sending …", any other "queued … for …" and an outbox entry.
    pub(super) fn send(
        &mut self,
        roster: Option<&FakeStatus>,
        filename: &str,
        peer: &str,
        data: Vec<u8>,
    ) -> Reply {
        let filename = std::path::Path::new(filename)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let Some(resolved) = roster.and_then(|r| r.resolve_flexible(peer)) else {
            return Reply::error(format!("unknown peer '{peer}'"));
        };
        let size = data.len() as u64;
        let active = roster.is_some_and(|r| {
            r.networks.iter().flat_map(|n| n.peers.iter()).any(|p| {
                p.endpoint_id.to_string() == resolved
                    && p.state == ray_proto::ipc::PeerState::Active
            })
        });
        let id = self.next();
        let short = resolved[..10].to_owned();
        // Registered as offered either way (rf:src/daemon/file_service.rs:1311-1313).
        self.transfers.push(FakeTransfer {
            id,
            outgoing: true,
            peer: short.clone(),
            filename: filename.clone(),
            size,
            transferred: 0,
            state: TransferFileState::Offered,
            destination: None,
            done_at: None,
            error: None,
            receive: None,
        });
        let message = if active {
            format!("sending {filename} ({}) to {peer}", size_text(size))
        } else {
            let outbox_id = self.next();
            self.outbox
                .push((outbox_id, short, filename.clone(), size, id));
            format!(
                "queued {filename} ({}) for {peer}; it delivers when the peer comes online (see `ray files`)",
                size_text(size)
            )
        };
        self.sent.push(FakeSent {
            peer: peer.to_owned(),
            resolved,
            filename,
            data,
        });
        Reply::ok(message)
    }

    /// `AcceptFile`, `RejectFile` and a stray `SendFileBegin`/`SendFileFd`
    /// on the wrong OS, after the caller check. `None`: not a file request.
    pub(super) fn answer(&mut self, req: &IpcMessage) -> Option<Reply> {
        self.settle();
        match req {
            IpcMessage::ListFiles => {
                let list = self.list();
                let cell = std::sync::Mutex::new(Some(list));
                Some(Reply::with(move || {
                    cell.lock().unwrap().take().unwrap_or(IpcMessage::FileList {
                        files: Vec::new(),
                        outbox: Vec::new(),
                        transfers: Vec::new(),
                    })
                }))
            }
            // rf:src/daemon/file_service/receive.rs:168-206, 342-381.
            IpcMessage::AcceptFile { id, output } => {
                let Some(i) = self.pending.iter().position(|f| f.id == *id) else {
                    return err(format!("no pending file with id {id}"));
                };
                // Rayfish resolves a relative path against its own working
                // directory (rf:src/cli/files.rs:472-474); the fake refuses
                // one so a client that sends it is caught.
                if let Some(dir) = output
                    && !std::path::Path::new(dir).is_absolute()
                {
                    return err(format!(
                        "cannot save the file: fake ray: '{dir}' is relative to the daemon's working directory"
                    ));
                }
                self.accepts.push(FakeAccept {
                    id: *id,
                    output: output.clone(),
                });
                let file = self.pending.remove(i);
                let dir = output
                    .clone()
                    .unwrap_or_else(|| "/var/root/Downloads".to_owned());
                let dest = std::path::Path::new(&dir)
                    .join(&file.filename)
                    .to_string_lossy()
                    .into_owned();
                if self.accept_writes {
                    let size = usize::try_from(file.size.min(1024 * 1024)).unwrap_or(0);
                    let written = std::fs::create_dir_all(&dir)
                        .and_then(|()| std::fs::write(&dest, vec![0u8; size]));
                    if let Err(e) = written {
                        return err(format!("cannot save the file: {e}"));
                    }
                }
                // Listed canonicalized, the reply keeps the path as asked
                // (rf:src/daemon/file_service/receive.rs:375,380): `\\?\C:\…`
                // on Windows, through any link on the way.
                let listed = std::fs::canonicalize(&dest)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| dest.clone());
                let tid = self.next();
                let stopped = Arc::new(AtomicBool::new(false));
                let (state, transferred, destination, done_at) = if self.accept_delay.is_zero() {
                    (TransferFileState::Done, file.size, Some(listed), None)
                } else {
                    (
                        TransferFileState::Transferring,
                        0,
                        None,
                        Some((Instant::now() + self.accept_delay, listed)),
                    )
                };
                self.transfers.push(FakeTransfer {
                    id: tid,
                    outgoing: false,
                    peer: short_hex(file.from_seed),
                    filename: file.filename.clone(),
                    size: file.size,
                    transferred,
                    state,
                    destination,
                    done_at,
                    error: None,
                    receive: Some((file, stopped.clone())),
                });
                // A canceled receive answers its accept with the error
                // (rf:src/daemon/file_service/receive.rs:279-286, 354-358;
                // file_service.rs:1087-1090).
                let (id, saved) = (*id, format!("saved to {dest}"));
                Some(
                    Reply::with(move || {
                        if stopped.load(Ordering::SeqCst) {
                            IpcMessage::Error {
                                message: format!(
                                    "receive canceled; retry with `ray files accept {id}`"
                                ),
                            }
                        } else {
                            IpcMessage::Ok {
                                message: saved.clone(),
                            }
                        }
                    })
                    .delay(self.accept_delay),
                )
            }
            // rf:src/daemon/file_service.rs:1806-1853.
            IpcMessage::RejectFile { id } => {
                let Some(i) = self.pending.iter().position(|f| f.id == *id) else {
                    return err(format!("no pending file with id {id}"));
                };
                let file = self.pending.remove(i);
                Some(Reply::ok(format!(
                    "declined {} from {}",
                    file.filename,
                    short_hex(file.from_seed)
                )))
            }
            // rf:src/daemon/file_service.rs:1706-1736: a receive by that id
            // first (F-3: its fetch stops, the transfer fails with "receive
            // canceled" and the offer goes back in the queue with its id,
            // file_service/receive.rs:279-286, 354-358, file_service.rs:
            // 330-354), then an outgoing transfer that is offered or moving
            // (transfers.rs:279-294), whose queued send leaves the outbox too.
            IpcMessage::CancelTransfer { id } => {
                self.cancels.push(*id);
                let now = Instant::now();
                if let Some(t) = self
                    .transfers
                    .iter_mut()
                    .find(|t| t.id == *id && t.receiving(now))
                {
                    t.state = TransferFileState::Failed;
                    t.error = Some("receive canceled".into());
                    t.done_at = None;
                    if let Some((offer, stopped)) = &t.receive {
                        stopped.store(true, Ordering::SeqCst);
                        self.returning
                            .push((now + self.return_delay, offer.clone()));
                    }
                    return Some(Reply::ok(format!(
                        "canceled file transfer {id}; the offer stays in `ray files`"
                    )));
                }
                let Some(t) = self.transfers.iter_mut().find(|t| {
                    t.id == *id
                        && t.outgoing
                        && matches!(
                            t.state,
                            TransferFileState::Offered | TransferFileState::Transferring
                        )
                }) else {
                    return err(format!("no active transfer with id {id}"));
                };
                t.state = TransferFileState::Failed;
                self.outbox.retain(|entry| entry.4 != *id);
                Some(Reply::ok(format!("canceled file transfer {id}")))
            }
            // Windows: rf:src/daemon/ipc_dispatch.rs:696-711.
            #[cfg(windows)]
            IpcMessage::SendFileFd { .. } => err("SendFileFd is unavailable on this platform"),
            // Unix: the dispatcher's catch-all (rf:src/daemon/ipc_dispatch.rs:891).
            #[cfg(unix)]
            IpcMessage::SendFileBegin { .. } => err(format!("unexpected message: {req:?}")),
            IpcMessage::SendFileChunk { .. } | IpcMessage::SendFileStaged { .. } => {
                err(INTERNAL_FILE_FRAME)
            }
            // Path sends are root's (rf:src/daemon/ipc_dispatch.rs:72-78);
            // the fake's caller is never root.
            IpcMessage::SendFile { .. } => {
                err("permission denied: sending a file by path requires root; \
                 update the ray CLI, which sends an open file instead")
            }
            _ => None,
        }
    }
}

impl FakeFiles {
    /// A transfer row for a send from this node (tests seed progress).
    pub(super) fn add_outgoing(
        &mut self,
        peer: String,
        filename: &str,
        size: u64,
        transferred: u64,
        state: &str,
    ) -> u64 {
        let id = self.next();
        let state = match state {
            "offered" => TransferFileState::Offered,
            "transferring" => TransferFileState::Transferring,
            "done" => TransferFileState::Done,
            _ => TransferFileState::Failed,
        };
        self.transfers.push(FakeTransfer {
            id,
            outgoing: true,
            peer,
            filename: filename.to_owned(),
            size,
            transferred: transferred.min(size),
            state,
            destination: None,
            done_at: None,
            error: None,
            receive: None,
        });
        id
    }
}
