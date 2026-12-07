//! `nestwork daemon`. Slice S6.
//!
//! Runs the engine in the foreground until SIGINT (Ctrl-C) or SIGTERM, then
//! shuts it down cleanly: both sockets removed, exit 0. The signal handlers
//! are installed before the sockets exist, so a signal that arrives as soon
//! as the engine is reachable is still a clean stop.

use std::process::ExitCode;

use nest_core::Paths;
use nest_core::engine::{Engine, EngineConfig};
use nest_core::ray::RayClient;
use tokio::signal::unix::{SignalKind, signal};

/// Run the Nestwork engine in the foreground (Ctrl-C stops it)
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let paths = Paths::from_env()?;
    let handle = Engine::start(EngineConfig::new(paths.clone(), RayClient::from_env())).await?;
    println!("Nestwork engine running.");
    println!(
        "  fingerprint: {}",
        handle.engine().identity().fingerprint()
    );
    println!("  control:     {}", paths.control_socket().display());
    println!("  link:        {}", paths.link_socket().display());
    println!("Press Ctrl-C to stop.");
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    handle.shutdown().await;
    println!("Engine stopped.");
    Ok(ExitCode::SUCCESS)
}
