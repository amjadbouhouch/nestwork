//! `nestwork ping`. Slice S1.

use std::fmt::Write as _;
use std::process::ExitCode;
use std::time::Duration;

use nest_core::NestError;
use nest_core::ray::{Machine, PingReport, RayClient, client::MAX_PING_COUNT};

/// Check whether a peer answers right now
///
/// Sends live probes through Rayfish. Exit 0 if at least one reply came,
/// 1 if none did.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Hostname, short id, full endpoint id or mesh IPv6 (see `nestwork peers`)
    pub peer: String,
    /// Number of probes
    #[arg(short, long, default_value_t = 3,
          value_parser = clap::value_parser!(u32).range(1..=MAX_PING_COUNT as i64))]
    pub count: u32,
    /// Delay between probes in milliseconds
    #[arg(short, long, default_value_t = 1000,
          value_parser = clap::value_parser!(u64).range(0..=10_000))]
    pub interval: u64,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let client = RayClient::from_env();
    let overview = client.overview().await?;
    let machine = overview.find(&args.peer)?;
    // Dial by mesh IPv6: exact, no DNS, no name resolution on the daemon side.
    let report = client
        .ping(
            &machine.ipv6().to_string(),
            args.count,
            Duration::from_millis(args.interval),
        )
        .await?;
    print!("{}", render_text(machine, &report));
    if report.received() == 0 {
        return Err(NestError::PeerOffline {
            peer: machine.name().to_owned(),
        }
        .into());
    }
    Ok(ExitCode::SUCCESS)
}

/// The `ping` text.
pub fn render_text(m: &Machine, r: &PingReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "PING {} ({}) on {}, {}",
        m.name(),
        m.ipv6(),
        r.network,
        r.conn
    );
    for (i, p) in r.probes.iter().enumerate() {
        let _ = match p {
            Some(ms) => writeln!(out, "probe {}: {ms:.1} ms", i + 1),
            None => writeln!(out, "probe {}: no reply", i + 1),
        };
    }
    let _ = write!(
        out,
        "{} sent, {} received, {}% loss",
        r.sent(),
        r.received(),
        r.loss_percent()
    );
    if let Some((min, avg, max)) = r.rtt_stats() {
        let _ = write!(out, "; rtt min/avg/max {min:.1}/{avg:.1}/{max:.1} ms");
    }
    out.push('\n');
    out
}
