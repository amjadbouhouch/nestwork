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
//!
//! Windows (X-WA1): the tray app starts this (`engine_host.rs`) and reads
//! the same exit statuses: 0 with "already running" means another engine
//! holds the lock. The app exe is a GUI-subsystem program: it has no
//! console, even when started from one, so it runs until it is ended (Task
//! Manager, sign-out). The Ctrl-C / Ctrl-Break / close handlers cover a
//! console attached to it some other way, as `nestwork daemon` has.

use std::process::ExitCode;

use nest_core::engine::{Engine, EngineConfig};
use nest_core::error::NestError;
use nest_core::ray::RayClient;
use nest_core::ray::mutate::RayAdmin;
use nest_core::ray::receive::ReceiveOptions;
use nest_core::services::device_os::rule::RuleConfig;
use nest_core::{Paths, Result};
#[cfg(unix)]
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
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = (
        signal(SignalKind::interrupt())?,
        signal(SignalKind::terminate())?,
    );
    #[cfg(windows)]
    let (mut interrupt, mut terminate, mut ctrl_break) = (
        tokio::signal::windows::ctrl_c()?,
        tokio::signal::windows::ctrl_close()?,
        tokio::signal::windows::ctrl_break()?,
    );
    let paths = Paths::from_env()?;
    // The IPv4 bridge runs on Windows only (Rayfish bridges elsewhere).
    // The OS answer (M-R5) runs everywhere; it reads Rayfish's status every
    // 15 s even while nothing uses the engine. Its firewall rule (M-R6) is
    // checked every minute and needs operator rights. Auto-accept of files
    // (F-2) reads Rayfish's file lists every 3 s and saves offers into
    // Downloads unless "Require approval" is on.
    let config = EngineConfig {
        ipv4_bridge: true,
        device_os: true,
        device_os_rule: Some(RuleConfig::new(RayAdmin::from_env())),
        receive: Some(ReceiveOptions::new(RayAdmin::from_env())),
        ..EngineConfig::new(paths.clone(), RayClient::from_env())
    };
    let handle = Engine::start(config).await?;
    // Log lines (launchd log file; Windows: the app's engine log): ids and
    // paths only, no secrets.
    println!(
        "Nestwork engine running (fingerprint {}, control {})",
        handle.engine().identity().fingerprint(),
        handle.engine().control_endpoint().display()
    );
    #[cfg(unix)]
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    #[cfg(windows)]
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
        _ = ctrl_break.recv() => {}
    }
    handle.shutdown().await;
    println!("Nestwork engine stopped.");
    Ok(())
}
