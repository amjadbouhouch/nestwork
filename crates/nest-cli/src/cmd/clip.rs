//! `nestwork clip`. Slice S8.
//!
//! Every subcommand goes through the running engine (`nestwork daemon`):
//! the engine owns the clipboard (on Linux the process that sets the
//! clipboard must stay alive to serve it), the echo guard and the peer
//! links. Only `clip auto on|off` and `clip status` also work without an
//! engine: they write or read the saved setting (`clip.toml`), which the
//! engine reads when it starts.

use std::fmt::Write as _;
use std::process::ExitCode;
use std::time::Duration;

use nest_core::clip::{ClipEvent, ClipSettings, ClipStatus};
use nest_core::control::ControlClient;
use nest_core::{NestError, Paths};

use super::engine::clean;
use super::pending::{unix_now, when};

/// Reply deadline for push/pull: the engine dials the peer first
/// (its whole dial is bounded at 30 s, plus the transfer).
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(45);

/// Copy text between machines: push, pull, or automatic sync
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Send this machine's clipboard text to <peer>
    Push {
        /// Machine name, short id or endpoint id (see `nestwork peers`)
        peer: String,
    },
    /// Replace this machine's clipboard with <peer>'s clipboard text
    Pull {
        /// Machine name, short id or endpoint id (see `nestwork peers`)
        peer: String,
    },
    /// Send every new copy to your approved, online machines (off by default)
    Auto {
        #[arg(value_enum)]
        state: OnOff,
    },
    /// Show automatic sync and the last transfers
    Status,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let client = ControlClient::new(&paths);
    match args.command {
        Command::Push { peer } => {
            let r = client
                .with_reply_timeout(TRANSFER_TIMEOUT)
                .clip_push(&peer)
                .await?;
            println!("Sent {} to {:?}.", bytes(r.bytes), clean(&r.peer));
        }
        Command::Pull { peer } => {
            let r = client
                .with_reply_timeout(TRANSFER_TIMEOUT)
                .clip_pull(&peer)
                .await?;
            println!(
                "Copied {} from {:?} to this machine's clipboard.",
                bytes(r.bytes),
                clean(&r.peer)
            );
        }
        Command::Auto { state } => {
            let on = matches!(state, OnOff::On);
            match client.clip_auto(on).await {
                Ok(s) => println!("Automatic clipboard sync is {}.", on_off(s.auto)),
                Err(NestError::EngineUnavailable { .. }) => {
                    let p = paths.clone();
                    tokio::task::spawn_blocking(move || ClipSettings { auto: on }.save(&p))
                        .await??;
                    println!(
                        "Automatic clipboard sync is {} (saved; the engine is not running, \
                         it applies when `nestwork daemon` starts).",
                        on_off(on)
                    );
                }
                Err(e) => return Err(e.into()),
            }
        }
        Command::Status => match client.clip_status().await {
            Ok(s) => print!("{}", render_status(&s, unix_now())),
            Err(NestError::EngineUnavailable { .. }) => {
                let p = paths.clone();
                let saved = tokio::task::spawn_blocking(move || ClipSettings::load(&p)).await??;
                println!("Engine:      not running (start it with `nestwork daemon`)");
                println!("Auto sync:   {} (saved)", on_off(saved.auto));
                return Ok(ExitCode::from(super::exit::UNAVAILABLE));
            }
            Err(e) => return Err(e.into()),
        },
    }
    Ok(ExitCode::SUCCESS)
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn bytes(n: u64) -> String {
    if n == 1 {
        "1 byte".to_owned()
    } else {
        format!("{n} bytes")
    }
}

/// The `clip status` text.
fn render_status(s: &ClipStatus, now: u64) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Auto sync:   {}", on_off(s.auto));
    let _ = writeln!(out, "Clipboard:   {}", clean(&s.backend));
    let _ = writeln!(
        out,
        "Passwords:   {}",
        if s.concealed_check {
            "password-manager copies are never sent"
        } else {
            "this OS cannot tell password-manager copies apart; keep auto sync off \
             if you copy secrets"
        }
    );
    let _ = writeln!(out, "Limit:       {}", bytes(s.max_bytes));
    let event = |e: &Option<ClipEvent>| match e {
        Some(e) => format!(
            "{} {:?}, {}",
            bytes(e.bytes),
            clean(&e.peer),
            when(e.at, now)
        ),
        None => "none".to_owned(),
    };
    let _ = writeln!(
        out,
        "Sent:        {} (last: {})",
        s.sent,
        event(&s.last_sent)
    );
    let _ = writeln!(
        out,
        "Received:    {} (last: {})",
        s.received,
        event(&s.last_received)
    );
    if let Some(e) = &s.last_error {
        let _ = writeln!(out, "Last error:  {}", clean(e));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text_names_the_state_and_cleans_names() {
        let s = ClipStatus {
            auto: true,
            backend: "system".into(),
            concealed_check: false,
            max_bytes: 262_144,
            sent: 2,
            received: 1,
            last_sent: Some(ClipEvent {
                peer: "desk\u{1b}[2J".into(),
                bytes: 5,
                at: 0,
            }),
            last_received: None,
            last_error: None,
        };
        let t = render_status(&s, 100);
        assert!(t.contains("Auto sync:   on"), "{t}");
        assert!(t.contains("keep auto sync off"), "{t}");
        assert!(t.contains("5 bytes \"desk?[2J\""), "{t}");
        assert!(!t.contains('\u{1b}'), "{t:?}");
        assert!(t.contains("Received:    1 (last: none)"), "{t}");
    }
}
