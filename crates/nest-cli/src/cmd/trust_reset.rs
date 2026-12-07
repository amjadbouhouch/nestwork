//! `nestwork trust-reset`. Slices S3 (SSH host key) and S5 (engine key).
//!
//! Forgets both trust-on-first-use pins of a peer: its SSH host key
//! (`known_peers.toml`) and the nest-link key of its engine (`pinned` in
//! `approvals.toml`). The engine-key part goes to the file directly, whether
//! or not `nestwork daemon` runs: the write holds the approvals file lock and
//! a running engine re-reads the file when it changes, so no control request
//! is needed. The query is resolved to one endpoint id across both files
//! first; an ambiguous query resets nothing. Only pins change; the approved list (keyed by engine key) does
//! not: a key already approved is trusted again at once, any other key stays
//! pending until `nestwork approve`.

use std::process::ExitCode;

use anyhow::Context;
use nest_core::Paths;
use nest_core::approvals::ApprovalStore;
use nest_core::ray::model::clean_text;
use nest_core::ssh::{KnownPeers, SshPeer};

/// Forget the pinned SSH host key and engine key of a peer
///
/// Use it after a peer was reinstalled or got a new host key or engine key
/// on purpose. The next connection to that peer pins the keys it offers and
/// reports a new host key. An engine key that is not on your approved list
/// stays pending until `nestwork approve`; until then the peer's answers are
/// not used (`clip pull`, `services <peer>`), but a manual `clip push` is
/// sent to the newly pinned engine.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Peer name, Rayfish endpoint id, or an endpoint id prefix (8+ chars)
    pub peer: String,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let known = KnownPeers::new(&paths);
    let approvals = ApprovalStore::new(&paths);

    // Resolve the query to one machine across both stores before writing
    // anything: a peer that names itself like the start of another's id must
    // not win because the two sit in different files.
    let query = args.peer.clone();
    let k = known.clone();
    let mut ids = tokio::task::spawn_blocking(move || k.matching_ids(&query))
        .await
        .context("trust-reset task failed")??;
    ids.extend(approvals.matching_pinned_ids(args.peer.clone()).await?);
    ids.sort();
    ids.dedup();
    if ids.contains(&args.peer) {
        // An exact endpoint id wins outright.
        ids = vec![args.peer.clone()];
    }
    let endpoint_id = match ids.as_slice() {
        [] => anyhow::bail!(
            "no pinned host key or engine key for {:?} (in {} and {})",
            clean_text(&args.peer),
            paths.known_peers().display(),
            paths.approvals().display()
        ),
        [one] => one.clone(),
        many => anyhow::bail!(
            "{:?} matches several machines ({}); nothing was reset. Pass the full endpoint id",
            clean_text(&args.peer),
            many.iter()
                .map(|id| clean_text(id))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };

    let id = endpoint_id.clone();
    let host = tokio::task::spawn_blocking(move || known.forget_endpoint(&id))
        .await
        .context("trust-reset task failed")??;
    // Shown before the engine step: if that fails, the host key is gone anyway.
    if let Some(f) = &host {
        // The stored name came from the peer: show it sanitized and quoted.
        let label = SshPeer::new(f.endpoint_id.clone(), None, f.pinned.name.clone()).label();
        println!(
            "forgot host key {} of {label:?} ({}); the next connection pins the key it offers",
            f.fingerprint(),
            f.endpoint_id
        );
    }
    let engine = approvals.unpin_endpoint(endpoint_id.clone()).await?;
    if let Some(p) = &engine {
        let label = SshPeer::new(p.endpoint_id.clone(), None, p.name.clone()).label();
        println!(
            "forgot engine key {} of {label:?} ({}); the next link pins the key it offers; \
             a key that is not on your approved list stays pending until `nestwork approve`",
            p.key.fingerprint(),
            clean_text(&p.endpoint_id)
        );
    }
    if host.is_none() && engine.is_none() {
        // Both pins went away between the lookup and the write.
        anyhow::bail!(
            "no pinned host key or engine key for {:?} any more",
            clean_text(&args.peer)
        );
    }
    Ok(ExitCode::SUCCESS)
}
