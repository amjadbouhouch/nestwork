//! `nestwork trust-reset`. Slice S3.

use std::process::ExitCode;

use anyhow::Context;
use nest_core::Paths;
use nest_core::ssh::{KnownPeers, SshPeer};

/// Forget the pinned SSH host key of a peer
///
/// Use it after a peer was reinstalled or got a new host key on purpose.
/// The next connection to that peer pins the key it offers and reports it
/// as a new host key.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Peer name, Rayfish endpoint id, or an endpoint id prefix (8+ chars)
    pub peer: String,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let store = KnownPeers::new(&paths);
    let query = args.peer.clone();
    let forgotten = tokio::task::spawn_blocking(move || store.forget(&query))
        .await
        .context("trust-reset task failed")??;
    match forgotten {
        Some(f) => {
            // The stored name came from the peer: show it sanitized and quoted.
            let label = SshPeer::new(f.endpoint_id.clone(), None, f.pinned.name.clone()).label();
            println!(
                "forgot host key {} of {label:?} ({}); the next connection pins the key it offers",
                f.fingerprint(),
                f.endpoint_id
            );
            Ok(ExitCode::SUCCESS)
        }
        None => anyhow::bail!(
            "no pinned host key for {:?} in {}",
            args.peer,
            paths.known_peers().display()
        ),
    }
}
