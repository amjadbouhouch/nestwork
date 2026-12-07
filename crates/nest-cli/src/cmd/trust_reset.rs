//! `nestwork trust-reset`. Slices S3 (SSH host key) and S5 (engine key).
//!
//! Forgets both trust-on-first-use pins of a peer: its SSH host key
//! (`known_peers.toml`) and the nest-link key of its engine (`pinned` in
//! `approvals.toml`). The engine-key part goes to the file directly, whether
//! or not `nestwork daemon` runs: the write holds the approvals file lock and
//! a running engine re-reads the file when it changes, so no control request
//! is needed. Nothing is approved here: the engine answering there next is
//! pinned as new and is not on the approved list until `nestwork approve`.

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
/// reports a new host key; a new engine key is not approved until you run
/// `nestwork approve` for it.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Peer name, Rayfish endpoint id, or an endpoint id prefix (8+ chars)
    pub peer: String,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let store = KnownPeers::new(&paths);
    let query = args.peer.clone();
    let host = tokio::task::spawn_blocking(move || store.forget(&query))
        .await
        .context("trust-reset task failed")??;
    // The machine the host key belonged to names the engine pin exactly;
    // otherwise match the engine pins the same way.
    let engine_query = host
        .as_ref()
        .map_or_else(|| args.peer.clone(), |f| f.endpoint_id.clone());
    let engine = ApprovalStore::new(&paths).unpin_peer(engine_query).await?;

    if let Some(f) = &host {
        // The stored name came from the peer: show it sanitized and quoted.
        let label = SshPeer::new(f.endpoint_id.clone(), None, f.pinned.name.clone()).label();
        println!(
            "forgot host key {} of {label:?} ({}); the next connection pins the key it offers",
            f.fingerprint(),
            f.endpoint_id
        );
    }
    if let Some(p) = &engine {
        let label = SshPeer::new(p.endpoint_id.clone(), None, p.name.clone()).label();
        println!(
            "forgot engine key {} of {label:?} ({}); the next link pins the key it offers, \
             which is not approved until you run `nestwork approve` for it",
            p.key.fingerprint(),
            clean_text(&p.endpoint_id)
        );
    }
    if host.is_none() && engine.is_none() {
        anyhow::bail!(
            "no pinned host key or engine key for {:?} (in {} and {})",
            clean_text(&args.peer),
            paths.known_peers().display(),
            paths.approvals().display()
        );
    }
    Ok(ExitCode::SUCCESS)
}
