//! `Nestwork --engine`: the engine LaunchAgent (S-M4). Runs exactly what
//! `nestwork daemon` runs (`nest-cli/src/cmd/daemon.rs`), headless, before
//! any Tauri/AppKit setup: same `Engine::start` config, clean stop on SIGTERM
//! (launchd's stop) and SIGINT, sockets removed.
//!
//! Exit status matters to launchd (`KeepAlive {SuccessfulExit=false}`):
//! - another engine holds the lock (a terminal `nestwork daemon`): one line,
//!   exit 0, so launchd does not respawn us in a loop;
//! - a real failure (unusable home, bind error, …): exit 1, launchd restarts
//!   us (with its own throttle);
//! - a clean stop: exit 0.

use std::process::ExitCode;

use nest_core::engine::{Engine, EngineConfig};
use nest_core::error::NestError;
use nest_core::ray::RayClient;
use nest_core::{Paths, Result};
use tokio::signal::unix::{SignalKind, signal};

use crate::exit;

pub fn run() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Nestwork engine: cannot start async runtime: {e}");
            return ExitCode::from(exit::FAILURE);
        }
    };
    match runtime.block_on(serve()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(NestError::EngineAlreadyRunning { .. }) => {
            // Not an error for the LaunchAgent: the user's engine is up.
            eprintln!("Nestwork engine: another engine is already running for this home; exiting");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Nestwork engine: {e}");
            ExitCode::from(exit::FAILURE)
        }
    }
}

async fn serve() -> Result<()> {
    // Handlers first, as daemon.rs: a signal right after the sockets appear
    // is still a clean stop.
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let paths = Paths::from_env()?;
    let handle = Engine::start(EngineConfig::new(paths.clone(), RayClient::from_env())).await?;
    // Log lines (launchd log file): ids and paths only, no secrets.
    println!(
        "Nestwork engine running (fingerprint {}, control {})",
        handle.engine().identity().fingerprint(),
        paths.control_socket().display()
    );
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    handle.shutdown().await;
    println!("Nestwork engine stopped.");
    Ok(())
}
