//! `nestwork send <machine> <file>…`. Slice F-1 (orchestrator decision,
//! CHANGELOG).
//!
//! Each file goes to Rayfish on its own connection, as `ray send` does
//! (`RayAdmin::send_file`); a file that fails does not stop the others,
//! except when Rayfish itself is out of reach or refuses this user, which
//! would fail every file the same way.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::Machine;
use nest_core::ray::mutate::RayAdmin;
use nest_core::ray::transfer::{SentFile, find_machine_for_send, format_size};

/// Send files to one of your machines
///
/// Rayfish offers each file to the machine. A machine running Nestwork
/// saves it in its Downloads folder as it arrives, unless "Require
/// approval" is on there (then it waits for `nestwork files accept <id>` or
/// the Files page of its Nestwork window). A machine that is offline gets
/// the offer when it comes online. Sending needs operator rights on Rayfish.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Machine to send to: hostname, `<host>.<network>.ray` name, short id,
    /// full endpoint id or mesh IPv6 (as `nestwork peers` shows them)
    pub machine: String,
    /// Files to send (regular files; folders are not sent)
    #[arg(required = true)]
    pub files: Vec<PathBuf>,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    let overview = admin.client().overview().await?;
    let machine = find_machine_for_send(&overview, &args.machine)?.clone();
    let mut failed = 0usize;
    for path in &args.files {
        match admin.send_file(&machine.endpoint_id, path).await {
            Ok(sent) => print!("{}", render_sent(&machine, &sent)),
            // These fail every file alike: stop at the first.
            Err(
                e @ (NestError::RayUnavailable { .. }
                | NestError::RayPermission { .. }
                | NestError::RaySocketUntrusted { .. }),
            ) => return Err(e.into()),
            Err(e) => {
                eprintln!("nestwork: {}: {e}", path.display());
                failed += 1;
            }
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} of {} files were not sent", args.files.len());
    }
    Ok(ExitCode::SUCCESS)
}

/// One line per file Rayfish took. Rayfish answers `queued …` when the
/// machine has no live link (rf:src/daemon/file_service.rs:1352-1362),
/// else `sending …`.
pub fn render_sent(machine: &Machine, sent: &SentFile) -> String {
    let mut out = String::new();
    let name = machine.display_name();
    let size = format_size(sent.size);
    if sent.message.starts_with("queued ") {
        let _ = writeln!(
            out,
            "Queued {} ({size}) for {name}: Rayfish offers it when {name} comes online.",
            sent.name
        );
    } else {
        let _ = writeln!(
            out,
            "Offered {} ({size}) to {name}: Nestwork there saves it in Downloads, or it waits \
             for someone to accept it if {name} requires approval (`nestwork files` shows \
             progress).",
            sent.name
        );
    }
    out
}
