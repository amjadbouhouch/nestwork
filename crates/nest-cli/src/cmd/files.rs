//! `nestwork files [accept <id> | reject <id> | approval on|off]`. Slice
//! F-1 (orchestrator decision, CHANGELOG); `approval` and the receiving
//! line: F-2 (owner decision 2026-12-10: files arrive without asking unless
//! "Require approval" is on).
//!
//! File names and machine names in the lists come from the sending machine
//! and Rayfish: cleaned in `nest_core::ray::transfer` and never put inside
//! a command hint (the hints name only ids Rayfish listed).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use nest_core::control::ControlClient;
use nest_core::ray::mutate::RayAdmin;
use nest_core::ray::receive::{FilesSettings, ReceiveView, SettingsReading, set_require_approval};
use nest_core::ray::transfer::{
    ACCEPT_WAIT, AcceptWatch, Accepted, FileQueues, downloads_dir, format_size,
};
use nest_core::{NestError, Paths};

/// See, accept and reject files your machines send you
///
/// Without a subcommand: the files waiting for you, your sends queued for
/// a machine that is offline, the transfers running or ended in the last
/// minute, and whether files arrive on their own. While the Nestwork engine
/// runs, it saves the files devices on your networks send into your
/// Downloads folder as they arrive, unless "Require approval" is on (`nestwork files approval
/// on`). Listing is open to any user; accepting and rejecting need operator
/// rights on Rayfish.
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
    /// Require approval for received files (on) or save them in Downloads
    /// as they arrive (off, the default)
    Approval {
        #[arg(value_enum)]
        state: OnOff,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

/// What the engine does with files sent to this machine, for the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Receiving {
    /// The engine accepts files on its own (its view).
    Engine(ReceiveView),
    /// An engine runs but does not accept files on its own (older).
    EngineWithout(SettingsReading),
    /// No engine answers.
    NoEngine(SettingsReading),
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
            let receiving = receiving().await?;
            print!("{}", render_list(&list, &receiving));
        }
        Some(Action::Approval { state }) => {
            let on = matches!(state, OnOff::On);
            let paths = Paths::from_env()?;
            let engine = set_require_approval(&paths, on).await?;
            print!("{}", render_approval(on, engine));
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
            let (accepted, watch) = admin.accept_file_watched(id, &into, ACCEPT_WAIT).await?;
            // Still arriving: the engine marks it as downloaded when Rayfish
            // lists it saved (review F-2 r1 #1).
            let followed = match &accepted {
                Accepted::Receiving | Accepted::Saved { file: None, .. } => {
                    Some(follow(watch).await)
                }
                Accepted::Saved { .. } => None,
            };
            print!(
                "{}",
                render_accepted(id, &into.display().to_string(), &accepted, followed)
            );
        }
        Some(Action::Reject { id }) => {
            let message = admin.reject_file(id).await?;
            println!("Rejected file {id}. Rayfish: {message}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Hand a receive still running to the engine; false when no engine
/// follows it.
async fn follow(watch: AcceptWatch) -> bool {
    let Ok(paths) = Paths::from_env() else {
        return false;
    };
    ControlClient::new(&paths)
        .files_watch(watch)
        .await
        .unwrap_or(false)
}

/// Ask the engine what it does with received files; without one, read the
/// saved setting.
async fn receiving() -> anyhow::Result<Receiving> {
    let paths = Paths::from_env()?;
    let saved = |paths: Paths| async move {
        tokio::task::spawn_blocking(move || FilesSettings::read(&paths)).await
    };
    Ok(match ControlClient::new(&paths).overview().await {
        Ok(v) => match v.receive {
            Some(r) => Receiving::Engine(*r),
            None => Receiving::EngineWithout(saved(paths).await?),
        },
        Err(_) => Receiving::NoEngine(saved(paths).await?),
    })
}

/// What `files approval on|off` says. `engine`: the running engine took it
/// (else the file was saved for the next start).
pub fn render_approval(on: bool, engine: bool) -> String {
    let what = if on {
        "Require approval is on: files sent to this machine wait until you accept them \
         (`nestwork files`)."
    } else {
        "Require approval is off: the Nestwork engine saves files that devices on your networks \
         send into your Downloads folder as they arrive."
    };
    if engine {
        format!("{what}\n")
    } else {
        format!("{what}\n(Saved; the Nestwork engine is not running, it applies when it starts.)\n")
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The receiving lines of the list (F-2).
pub fn render_receiving(r: &Receiving) -> String {
    let mut out = String::new();
    let saved_line = |out: &mut String, s: &SettingsReading, why: &str| {
        let _ = writeln!(
            out,
            "Require approval: {}. {why}, so files wait until you accept them.",
            on_off(s.require_approval())
        );
        if let Some(p) = s.problem() {
            let _ = writeln!(out, "Settings: {p}.");
        }
    };
    match r {
        Receiving::Engine(v) => {
            if v.require_approval {
                out.push_str("Require approval: on. Files wait until you accept them.\n");
            } else {
                let _ = writeln!(
                    out,
                    "Require approval: off. The Nestwork engine saves files that devices on your \
                     networks send into {} as they arrive.",
                    if v.folder.is_empty() {
                        "Downloads"
                    } else {
                        &v.folder
                    }
                );
                if let Some(p) = &v.paused {
                    let _ = writeln!(out, "Not now: {p}.");
                }
            }
            if let Some(e) = &v.settings_error {
                let _ = writeln!(out, "Settings: {e}.");
            }
        }
        Receiving::EngineWithout(s) => saved_line(
            &mut out,
            s,
            "The running Nestwork engine does not accept files on its own",
        ),
        Receiving::NoEngine(s) => saved_line(&mut out, s, "The Nestwork engine is not running"),
    }
    out
}

/// What an accept printed. `followed`: for a receive still running, whether
/// the engine took it to mark when it is saved (None: not asked).
pub fn render_accepted(id: u64, into: &str, accepted: &Accepted, followed: Option<bool>) -> String {
    let mut out = match accepted {
        Accepted::Saved {
            path: Some(path), ..
        } => format!("Saved file {id} to {path}\n"),
        Accepted::Saved {
            path: None,
            message,
            ..
        } => format!("Accepted file {id}. Rayfish: {message}\n"),
        Accepted::Receiving => format!(
            "Rayfish took file {id} and is still receiving it into {into}; \
             `nestwork files` shows its progress.\n"
        ),
    };
    if matches!(
        accepted,
        Accepted::Saved {
            marked: Some(false),
            ..
        }
    ) {
        out.push_str(NOT_MARKED_LINE);
    }
    if followed == Some(false) && cfg!(any(target_os = "macos", windows)) {
        out.push_str(
            "It is not marked as downloaded when it arrives: the Nestwork engine does not answer.\n",
        );
    }
    out
}

/// A saved file the accept could not mark as downloaded from the network.
pub const NOT_MARKED_LINE: &str =
    "Not marked as downloaded: open it only if you trust the device that sent it.\n";

pub fn render_list(list: &FileQueues, receiving: &Receiving) -> String {
    let receiving_text = render_receiving(receiving);
    if list.waiting.is_empty() && list.queued.is_empty() && list.transfers.is_empty() {
        return format!("No files waiting, queued or moving.\n{receiving_text}");
    }
    let notes = match receiving {
        Receiving::Engine(v) => v.notes.clone(),
        _ => Vec::new(),
    };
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
        for f in &list.waiting {
            if let Some(n) = notes.iter().find(|n| n.id == f.id) {
                let _ = writeln!(out, "File {} waits: {}", f.id, n.reason);
            }
        }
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
    out.push('\n');
    out.push_str(&receiving_text);
    out
}
