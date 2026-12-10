//! `nestwork daemon`. Slice S6.
//!
//! Runs the engine in the foreground until SIGINT (Ctrl-C) or SIGTERM, then
//! shuts it down cleanly: both sockets removed, exit 0. The signal handlers
//! are installed before the sockets exist, so a signal that arrives as soon
//! as the engine is reachable is still a clean stop.
//!
//! Windows: Ctrl-C and closing the console stop it (X-W0). The engine serves
//! its control pipe (X-W1) and has no link socket yet (X-W3).
//!
//! The engine runs with `device_os` on (M-R5): it answers other devices'
//! OS question on this machine's mesh addresses, so it reads Rayfish's
//! status every 15 s even while nothing uses it (otherwise only while a
//! client or link session is open).
//!
//! It also accepts files on their own (F-2, `nest_core::ray::receive`):
//! every 3 s it reads Rayfish's file lists and saves the files offered to
//! this machine into the user's Downloads, unless "Require approval" is on
//! (`nestwork files approval on`).

use std::process::ExitCode;

use nest_core::Paths;
use nest_core::engine::{Engine, EngineConfig};
use nest_core::ray::RayClient;
use nest_core::ray::mutate::RayAdmin;
use nest_core::ray::receive::ReceiveOptions;
use nest_core::services::device_os::rule::RuleConfig;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

/// Run the Nestwork engine in the foreground (Ctrl-C stops it)
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = (
        signal(SignalKind::interrupt())?,
        signal(SignalKind::terminate())?,
    );
    #[cfg(windows)]
    let (mut interrupt, mut terminate) = (
        tokio::signal::windows::ctrl_c()?,
        tokio::signal::windows::ctrl_close()?,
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
    println!("Nestwork engine running.");
    println!(
        "  fingerprint: {}",
        handle.engine().identity().fingerprint()
    );
    println!(
        "  control:     {}",
        handle.engine().control_endpoint().display()
    );
    #[cfg(unix)]
    println!("  link:        {}", paths.link_socket().display());
    #[cfg(windows)]
    println!("  link:        {}", super::engine::NO_LINK);
    println!("Press Ctrl-C to stop.");
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    handle.shutdown().await;
    println!("Engine stopped.");
    Ok(ExitCode::SUCCESS)
}
