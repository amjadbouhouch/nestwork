//! `nestwork files [accept <id> | reject <id>]`. Slice F-1 (orchestrator
//! decision, CHANGELOG).
//!
//! File names and machine names in the lists come from the sending machine
//! and Rayfish: cleaned in `nest_core::ray::transfer` and never put inside
//! a command hint (the hints name only ids Rayfish listed).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use nest_core::NestError;
use nest_core::ray::mutate::RayAdmin;
use nest_core::ray::transfer::{Accepted, FileQueues, downloads_dir, format_size};

/// See, accept and reject files your machines send you
///
/// Without a subcommand: the files waiting for you, your sends queued for
/// a machine that is offline, and the transfers running or ended in the
/// last minute. Listing is open to any user; accepting and rejecting need
/// operator rights on Rayfish.
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Option<Action>,
}

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Save a waiting file (into your Downloads folder unless --into)
    Accept {
        /// Id from `nestwork files`
        id: u64,
        /// Folder to save it in (Rayfish creates it if missing)
        #[arg(long, value_name = "FOLDER")]
        into: Option<PathBuf>,
    },
    /// Drop a waiting file without fetching it (the sender is not told)
    Reject {
        /// Id from `nestwork files`
        id: u64,
    },
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    match args.action {
        None => {
            let client = admin.client();
            // Names the senders when Rayfish's status can be read; short
            // ids otherwise.
            let overview = client.overview().await.ok();
            let list = client.list_files(overview.as_ref()).await?;
            print!("{}", render_list(&list));
        }
        Some(Action::Accept { id, into }) => {
            let into = match into {
                Some(dir) => std::path::absolute(&dir)?,
                None => downloads_dir().ok_or_else(|| {
                    NestError::Config(
                        "cannot find your home folder for Downloads; pass --into <folder>".into(),
                    )
                })?,
            };
            let accepted = admin.accept_file(id, &into).await?;
            print!(
                "{}",
                render_accepted(id, &into.display().to_string(), &accepted)
            );
        }
        Some(Action::Reject { id }) => {
            let message = admin.reject_file(id).await?;
            println!("Rejected file {id}. Rayfish: {message}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn render_accepted(id: u64, into: &str, accepted: &Accepted) -> String {
    match accepted {
        Accepted::Saved {
            path: Some(path), ..
        } => format!("Saved file {id} to {path}\n"),
        Accepted::Saved {
            path: None,
            message,
        } => format!("Accepted file {id}. Rayfish: {message}\n"),
        Accepted::Receiving => format!(
            "Rayfish took file {id} and is still receiving it into {into}; \
             `nestwork files` shows its progress.\n"
        ),
    }
}

pub fn render_list(list: &FileQueues) -> String {
    if list.waiting.is_empty() && list.queued.is_empty() && list.transfers.is_empty() {
        return "No files waiting, queued or moving.\n".into();
    }
    let mut out = String::new();
    if !list.waiting.is_empty() {
        out.push_str("Waiting for you:\n");
        let rows: Vec<Vec<String>> = list
            .waiting
            .iter()
            .map(|f| {
                vec![
                    f.id.to_string(),
                    f.from.label().to_owned(),
                    format_size(f.size),
                    f.name.clone(),
                ]
            })
            .collect();
        out.push_str(&super::table(&["ID", "FROM", "SIZE", "FILE"], &rows));
        out.push_str(
            "Accept with `nestwork files accept <id>` (saves into your Downloads folder) or \
             reject with `nestwork files reject <id>`. Sizes and names are what the sender says.\n",
        );
    }
    if !list.queued.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("Queued until the machine is online:\n");
        let rows: Vec<Vec<String>> = list
            .queued
            .iter()
            .map(|f| {
                vec![
                    f.id.to_string(),
                    f.to.label().to_owned(),
                    format_size(f.size),
                    f.name.clone(),
                ]
            })
            .collect();
        out.push_str(&super::table(&["ID", "TO", "SIZE", "FILE"], &rows));
    }
    if !list.transfers.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("Transfers:\n");
        let rows: Vec<Vec<String>> = list
            .transfers
            .iter()
            .map(|t| {
                let mut state = t.state.label().to_owned();
                if let Some(e) = &t.error {
                    let _ = write!(state, " ({e})");
                }
                vec![
                    t.id.to_string(),
                    if t.outgoing { "to" } else { "from" }.to_owned(),
                    t.peer.label().to_owned(),
                    format!("{} / {}", format_size(t.transferred), format_size(t.size)),
                    state,
                    t.name.clone(),
                ]
            })
            .collect();
        out.push_str(&super::table(
            &["ID", "WAY", "MACHINE", "PROGRESS", "STATE", "FILE"],
            &rows,
        ));
        for t in list.transfers.iter().filter(|t| t.saved_to.is_some()) {
            let _ = writeln!(
                out,
                "File {} was saved to {}",
                t.id,
                t.saved_to.as_deref().unwrap_or_default()
            );
        }
    }
    if list.truncated {
        out.push_str("\nRayfish listed more files than Nestwork shows; the rest were left out.\n");
    }
    out
}
