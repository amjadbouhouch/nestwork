//! Poll the clipboard every 500 ms, hash, ignore our own writes. Slice S8.
//!
//! Runs only while auto mode is on: with it off, the clipboard is not even
//! read. When it turns on, whatever is on the clipboard then is taken as
//! already handled ([`ClipSync::set_auto`]), so only copies made afterwards
//! are sent.
//!
//! A copy is sent once it stayed unchanged for the debounce time (default
//! one poll), so a burst of copies sends only the last one. Sending happens
//! in one sender task fed through a "latest value" slot: while a send is in
//! flight, newer copies replace each other and only the newest goes next.
//! Receivers also drop pushes older than the last one they applied
//! (sequence numbers, [`ClipSync::receive`]), so the last copy wins.
//!
//! Echo guard: texts this engine wrote after a receive or pull are recorded
//! by hash ([`ClipSync::claim_new`]), so they are never sent back.
//! The same text copied twice in a row is sent once.

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::sync::{ClipSync, Outgoing};
use super::{TextHash, read};
use crate::error::Result;
use crate::link::handshake::LocalInfo;
use crate::ray::Machine;

/// Where auto mode sends: the machines Rayfish knows (the sender filters
/// approved, reachable ones) and the identity to claim when dialing.
pub trait Targets: Send + Sync + 'static {
    fn targets(&self) -> impl Future<Output = Result<(Vec<Machine>, LocalInfo)>> + Send;
}

/// Run the watcher and its sender until `cancel`.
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
    // What was on the clipboard at the last poll, since when, and whether
    // it was dealt with.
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
            // `ClipSync::set_auto` took the baseline (the copy present when
            // auto mode turned on is already claimed); start fresh.
            current = None;
            decided = true;
            continue;
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(poll) => {}
            _ = auto.changed() => continue,
        }
        let snap = match read(sync.clipboard()).await {
            Ok(s) => {
                if read_failing {
                    tracing::info!("clipboard: readable again");
                    read_failing = false;
                }
                s
            }
            Err(e) => {
                // Once per failure streak: a missing clipboard must not fill the log.
                if !read_failing {
                    tracing::warn!(error = %e, "clipboard: cannot read; auto mode waits");
                    read_failing = true;
                }
                continue;
            }
        };
        let h = snap.text().map(|t| sync.hash(t));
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
        if let Some(out) = sync.outgoing(&snap) {
            latest.send_replace(Some(out));
        }
    }
}

async fn send_loop<T: Targets>(
    sync: Arc<ClipSync>,
    targets: T,
    mut latest: watch::Receiver<Option<Outgoing>>,
    cancel: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            r = latest.changed() => if r.is_err() { return },
        }
        let Some(out) = latest.borrow_and_update().clone() else {
            continue;
        };
        if !sync.auto() {
            continue;
        }
        let (machines, local) = match targets.targets().await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "clipboard: cannot list machines; not sent");
                continue;
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = sync.send_auto(out, machines, local) => {}
        }
    }
}
