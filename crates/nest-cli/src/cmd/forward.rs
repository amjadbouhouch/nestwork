//! `nestwork forward`. Slice S9. Opens a local listener: High review.
//!
//! `nestwork forward desktop:5432` listens on `127.0.0.1:5432` here (never
//! another address; there is no flag for it) and carries each connection
//! over mesh SSH (`direct-tcpip`) to `127.0.0.1:5432` on desktop. Runs in
//! the foreground until Ctrl-C (exit 0) or until the SSH session drops
//! (exit 1). A failed connection is reported and the forward keeps going.

use std::process::ExitCode;
use std::sync::Arc;

use nest_core::forward::{self, ForwardEnd, ForwardEvent};

use super::remote;

/// Forward a peer's port to 127.0.0.1 on this machine
///
/// Reaches a service that listens on 127.0.0.1 on another machine (Rayfish
/// never exposes those to the mesh). Programs here connect to
/// 127.0.0.1:<local port>; each connection goes over mesh SSH to
/// 127.0.0.1:<port> on the peer. Other users of this machine can connect to
/// the local port too while it is open. Ctrl-C stops it.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// `<peer>:<port>`, e.g. `desktop:5432`
    #[arg(value_parser = parse_forward_target)]
    pub target: ForwardTarget,
    /// Local port on 127.0.0.1 (default: the same as the peer's port; 0 = any free port)
    #[arg(long, value_name = "PORT")]
    pub local: Option<u16>,
    /// Login user on the peer (default: per-peer config, else your user name)
    #[arg(short, long)]
    pub user: Option<String>,
}

/// A parsed `<peer>:<port>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardTarget {
    pub peer: String,
    pub port: u16,
}

/// clap `value_parser`: `<peer>:<port>` with a port of 1-65535 (usage error
/// otherwise, exit 2).
pub fn parse_forward_target(spec: &str) -> Result<ForwardTarget, String> {
    let t = remote::parse_target(spec).map_err(|e| {
        e.replace(
            "<peer>:<path>, e.g. desktop:~/notes.md",
            "<peer>:<port>, e.g. desktop:5432",
        )
    })?;
    let port = match t.path.parse::<u16>() {
        Ok(p) if p != 0 && t.path.bytes().all(|b| b.is_ascii_digit()) => p,
        _ => return Err("the port must be a number from 1 to 65535, e.g. desktop:5432".into()),
    };
    Ok(ForwardTarget { peer: t.peer, port })
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let (machine, peer) = remote::resolve_peer(&args.target.peer).await?;
    let remote_port = args.target.port;
    let local_port = args.local.unwrap_or(remote_port);
    // Bind first: a busy local port fails before any network work.
    let listeners = forward::bind_local(local_port).await?;
    let session = Arc::new(remote::connect(&peer, args.user.as_deref()).await?);
    // Registered once, before we announce the forward, so a Ctrl-C right
    // after the announcement is caught (macOS and Linux only, like the app).
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    #[cfg(windows)]
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    let mut fwd = forward::local_with(
        session.clone(),
        remote_port,
        listeners,
        forward::ForwardOptions::default(),
    )?;
    let label = machine.label();
    let addrs: Vec<String> = fwd.local_addrs().iter().map(ToString::to_string).collect();
    println!(
        "Forwarding {} to port {remote_port} on {label}. Press Ctrl-C to stop.",
        addrs.join(" and ")
    );
    if fwd.local_addrs().len() == 1 {
        println!(
            "IPv6 loopback (::1) is not available on this machine; listening on 127.0.0.1 only."
        );
    }
    println!("Other users of this machine can connect to it while it runs.");

    // The event stream ends (None) once the forward has ended by itself.
    let end = loop {
        tokio::select! {
            _ = interrupt.recv() => break fwd.stop().await,
            ev = fwd.next_event() => match ev {
                Some(ev) => report(&ev, remote_port),
                None => break fwd.ended().await,
            },
        }
    };
    drop(fwd);
    if let Ok(session) = Arc::try_unwrap(session) {
        let _ = session.close().await;
    }
    match end {
        ForwardEnd::Stopped => {
            println!("Stopped.");
            Ok(ExitCode::SUCCESS)
        }
        ForwardEnd::SessionClosed => {
            anyhow::bail!(
                "the SSH session to {label} closed (offline or unreachable); forward stopped"
            )
        }
    }
}

/// Failures go to stderr; normal open/close stays quiet.
fn report(ev: &ForwardEvent, remote_port: u16) {
    match ev {
        ForwardEvent::Failed { id, error } => {
            eprintln!("nestwork: connection {id} to port {remote_port} failed: {error}");
        }
        ForwardEvent::Refused { id, max } => {
            eprintln!("nestwork: connection {id} refused: already {max} connections open");
        }
        ForwardEvent::AcceptError { error } => {
            eprintln!("nestwork: accepting a local connection failed: {error}");
        }
        ForwardEvent::Opened { .. } | ForwardEvent::Closed { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_needs_a_port_in_range() {
        assert_eq!(
            parse_forward_target("desktop:5432").unwrap(),
            ForwardTarget {
                peer: "desktop".into(),
                port: 5432
            }
        );
        assert_eq!(
            parse_forward_target("[fd00::2]:22").unwrap().peer,
            "fd00::2"
        );
        for bad in [
            "desktop:0",
            "desktop:65536",
            "desktop:x",
            "desktop:",
            "desktop",
            ":22",
            "d:+22",
            "d: 22",
        ] {
            assert!(parse_forward_target(bad).is_err(), "{bad}");
        }
    }
}
