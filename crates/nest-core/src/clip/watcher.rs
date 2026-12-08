//! Poll the clipboard every 500 ms, hash, ignore our own writes. Slice S8.
//!
//! Runs only while auto mode is on: with it off, the clipboard is not even
//! read. Whatever is on the clipboard when auto mode turns on, or when the
//! engine starts with it saved on, is the baseline ([`ClipSync::take_baseline`]):
//! already handled, so only copies made afterwards are sent.
//!
//! Each poll first asks for the clipboard's change marker (macOS and Windows
//! `changeCount`, [`Clipboard::change_marker`](super::Clipboard::change_marker));
//! while it stays the same, the clipboard is not read again. Where the OS has
//! no marker, every poll reads, and an oversized text costs only a bounded
//! hash ([`Hasher::hash`](super::Hasher::hash)).
//!
//! A copy is sent once it stayed unchanged for the debounce time (default
//! one poll), so a burst of copies sends only the last one. Each peer has
//! its own sender task fed through a "latest value" slot: while a send to
//! that peer is in flight, newer copies replace each other and only the
//! newest goes next; a slow or dead peer holds up no other peer. Receivers
//! also refuse auto pushes older than the last one they applied (sequence
//! numbers, [`ClipSync::receive`]), so the last copy wins.
//!
//! Auto mode off, then on again, never sends a copy queued before: every
//! [`ClipSync::set_auto`] starts a new generation, a copy carries the
//! generation loaded before the read that saw it, turning auto mode off
//! empties every peer slot, and a sender checks the generation before
//! dialing and again right before the push ([`ClipSync::is_current`]).
//!
//! Echo guard: texts this engine wrote after a receive or pull are recorded
//! by hash ([`ClipSync::claim_new`]), so they are never sent back.
//! The same text copied twice in a row is sent once.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::sync::{ClipSync, Outgoing};
use super::{Snapshot, TextHash, change_marker, read};
use crate::error::Result;
use crate::link::handshake::LocalInfo;
use crate::ray::Machine;

/// Where auto mode sends: the machines Rayfish knows (the sender filters
/// approved, reachable ones) and the identity to claim when dialing.
pub trait Targets: Send + Sync + 'static {
    fn targets(&self) -> impl Future<Output = Result<(Vec<Machine>, LocalInfo)>> + Send;
}

/// Run the watcher and its senders until `cancel`.
pub async fn run<T: Targets>(sync: Arc<ClipSync>, targets: T, cancel: CancellationToken) {
    let (latest_tx, latest_rx) = watch::channel::<Option<Outgoing>>(None);
    tokio::join!(
        poll_loop(sync.clone(), latest_tx, cancel.clone()),
        send_loop(sync, targets, latest_rx, cancel),
    );
}

async fn poll_loop(
    sync: Arc<ClipSync>,
    latest: watch::Sender<Option<Outgoing>>,
    cancel: CancellationToken,
) {
    let mut auto = sync.subscribe_auto();
    let poll = sync.options().poll_interval;
    let debounce = sync.options().debounce;
    // What was on the clipboard at the last read (its change marker, the
    // snapshot, the auto-mode generation loaded before that read, its
    // hash), since when, and whether it was dealt with.
    let mut marker: Option<i64> = None;
    let mut snap: Option<Snapshot> = None;
    let mut snap_generation = 0;
    let mut current: Option<TextHash> = None;
    let mut since = Instant::now();
    let mut decided = true;
    let mut read_failing = false;
    loop {
        if !*auto.borrow_and_update() {
            tokio::select! {
                _ = cancel.cancelled() => return,
                r = auto.wait_for(|on| *on) => if r.is_err() { return },
            }
            // `ClipSync::set_auto` took the baseline; start fresh, read next poll.
            marker = None;
            snap = None;
            current = None;
            decided = true;
            continue;
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(poll) => {}
            _ = auto.changed() => continue,
        }
        // Before the read: auto mode may change while we read, and a copy
        // read before a change must never count as current after it.
        let generation = sync.generation();
        let now_marker = change_marker(sync.clipboard()).await;
        let unchanged = now_marker.is_some() && now_marker == marker && snap.is_some();
        if unchanged && decided {
            continue;
        }
        if !unchanged {
            match read(sync.clipboard()).await {
                Ok(s) => {
                    if read_failing {
                        tracing::info!("clipboard: readable again");
                        read_failing = false;
                    }
                    marker = now_marker;
                    snap = Some(s);
                    snap_generation = generation;
                }
                Err(e) => {
                    // Once per failure streak: a missing clipboard must not fill the log.
                    if !read_failing {
                        tracing::warn!(error = %e, "clipboard: cannot read; auto mode waits");
                        read_failing = true;
                    }
                    marker = None;
                    continue;
                }
            }
        }
        let Some(s) = &snap else { continue };
        let h = s.text().map(|t| sync.hash(t));
        if sync.settle_baseline(h) {
            current = h;
            decided = true;
            continue;
        }
        if h != current {
            current = h;
            since = Instant::now();
            decided = false;
            if !debounce.is_zero() {
                continue;
            }
        }
        if decided || since.elapsed() < debounce {
            continue;
        }
        decided = true;
        // Empty or non-text: nothing to send, nothing to log.
        let Some(h) = h else { continue };
        if !sync.claim_new(h) {
            tracing::debug!(hash = %h, "clipboard: copy already handled; not sent");
            continue;
        }
        if let Some(out) = sync.outgoing(s, snap_generation) {
            latest.send_replace(Some(out));
        }
    }
}

/// One copy for one peer.
#[derive(Clone)]
struct Job {
    machine: Machine,
    local: LocalInfo,
    out: Outgoing,
}

async fn send_loop<T: Targets>(
    sync: Arc<ClipSync>,
    targets: T,
    mut latest: watch::Receiver<Option<Outgoing>>,
    cancel: CancellationToken,
) {
    // Per peer (endpoint id): the slot its sender task takes the next copy from.
    let mut peers: HashMap<String, watch::Sender<Option<Job>>> = HashMap::new();
    let mut tasks = JoinSet::new();
    let mut auto = sync.subscribe_auto();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            r = auto.changed() => {
                if r.is_err() { break }
                if !*auto.borrow_and_update() {
                    // Auto mode off: every queued copy is dropped (senders
                    // end after any push in flight).
                    peers.clear();
                }
                continue;
            }
            r = latest.changed() => if r.is_err() { break },
        }
        let Some(out) = latest.borrow_and_update().clone() else {
            continue;
        };
        if !sync.is_current(&out) {
            continue;
        }
        let listed = tokio::select! {
            _ = cancel.cancelled() => break,
            t = targets.targets() => t,
        };
        let (machines, local) = match listed {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "clipboard: cannot list machines; not sent");
                continue;
            }
        };
        // Auto mode may have changed while Rayfish answered.
        if !sync.is_current(&out) {
            continue;
        }
        let targets = sync.auto_targets(machines).await;
        if targets.is_empty() {
            tracing::debug!("clipboard: no approved machine online; nothing sent");
        }
        // A peer that is no longer a target: its task ends after any send in flight.
        peers.retain(|id, _| targets.iter().any(|m| &m.endpoint_id == id));
        for machine in targets {
            let slot = peers.entry(machine.endpoint_id.clone()).or_insert_with(|| {
                let (tx, rx) = watch::channel(None);
                tasks.spawn(peer_sender(sync.clone(), rx, cancel.clone()));
                tx
            });
            slot.send_replace(Some(Job {
                machine,
                local: local.clone(),
                out: out.clone(),
            }));
        }
        // Reap finished tasks.
        while tasks.try_join_next().is_some() {}
    }
    drop(peers);
    tasks.shutdown().await;
}

/// Sends to one peer, the newest copy each time; ends when its slot is
/// dropped (peer gone, watcher stopping) or on `cancel`.
async fn peer_sender(
    sync: Arc<ClipSync>,
    mut slot: watch::Receiver<Option<Job>>,
    cancel: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            r = slot.changed() => if r.is_err() { return },
        }
        let Some(job) = slot.borrow_and_update().clone() else {
            continue;
        };
        // Copied before auto mode last changed: never sent. `send_auto_one`
        // checks again right before the push.
        if !sync.is_current(&job.out) {
            continue;
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = sync.send_auto_one(&job.machine, &job.local, &job.out) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::approvals::ApprovalStore;
    use crate::clip::{ClipOptions, MemoryClipboard};
    use crate::config::Paths;
    use crate::identity::Identity;
    use crate::ray::RayClient;

    /// Rayfish that never answers.
    struct Stuck(Arc<AtomicBool>);

    impl Targets for Stuck {
        async fn targets(&self) -> Result<(Vec<Machine>, LocalInfo)> {
            self.0.store(true, Ordering::SeqCst);
            std::future::pending().await
        }
    }

    /// A `ClipSync` on a memory clipboard, polled every 10 ms, auto mode off.
    fn sync_with(debounce: Duration) -> (tempfile::TempDir, Arc<ClipSync>, MemoryClipboard) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("home")).unwrap();
        let clip = MemoryClipboard::new();
        let opts = ClipOptions {
            clipboard: Arc::new(clip.clone()),
            poll_interval: Duration::from_millis(10),
            debounce,
            ..ClipOptions::default()
        };
        let sync = ClipSync::new(
            paths.clone(),
            RayClient::new(tmp.path().join("no-ray.sock")),
            Arc::new(Identity::generate().unwrap()),
            ApprovalStore::new(&paths),
            opts,
            false,
        )
        .unwrap();
        (tmp, Arc::new(sync), clip)
    }

    async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Releases blocked clipboard reads when dropped (a failing test must
    /// not leave a blocking thread, and the runtime, waiting forever).
    struct ReleaseReads(MemoryClipboard);

    impl Drop for ReleaseReads {
        fn drop(&mut self) {
            self.0.block_reads(false);
        }
    }

    #[tokio::test]
    async fn a_copy_read_before_auto_off_and_on_is_never_current() {
        let (_tmp, sync, clip) = sync_with(Duration::ZERO);
        sync.set_auto(true).await.unwrap();
        let (tx, mut rx) = watch::channel::<Option<Outgoing>>(None);
        let cancel = CancellationToken::new();
        let poll = tokio::spawn(poll_loop(sync.clone(), tx, cancel.clone()));
        let _release = ReleaseReads(clip.clone());
        // The poll reads this copy, slowly...
        clip.block_reads(true);
        clip.copy("before");
        wait_until("the poll's read", || clip.blocked_reads() == 1).await;
        // ...while auto mode goes off, a new copy is made, and it comes back
        // on (its baseline read waits too).
        sync.set_auto(false).await.unwrap();
        clip.copy("after");
        let on = tokio::spawn({
            let sync = sync.clone();
            async move { sync.set_auto(true).await }
        });
        // One clipboard call at a time: the baseline read queues behind
        // the poll's.
        wait_until("the baseline read", || sync.clipboard().calls() == 2).await;
        clip.block_reads(false);
        on.await.unwrap().unwrap();
        // The poll hands "before" over, stamped with the generation it was
        // read in: never current, so never sent.
        tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|o| o.is_some()))
            .await
            .expect("the poll never handed the copy over")
            .unwrap();
        let out = rx.borrow().clone().unwrap();
        assert!(
            format!("{out:?}").contains(&sync.hash("before").to_string()),
            "{out:?}"
        );
        assert!(sync.auto());
        assert!(
            !sync.is_current(&out),
            "read before auto mode went off: {out:?}"
        );
        cancel.cancel();
        poll.await.unwrap();
    }

    #[tokio::test]
    async fn stops_while_waiting_for_the_machine_list() {
        let (_tmp, sync, clip) = sync_with(Duration::from_millis(10));
        sync.set_auto(true).await.unwrap();
        let asked = Arc::new(AtomicBool::new(false));
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(sync, Stuck(asked.clone()), cancel.clone()));
        clip.copy("new copy");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !asked.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the watcher never asked for machines");
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("the watcher did not stop while Rayfish was silent")
            .unwrap();
    }
}
