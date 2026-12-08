//! `nestwork engine`. Slice S6.
//!
//! Also holds what `pending`, `approve`, `deny`, `revoke` and `machines`
//! share: [`ApprovalsBackend`] asks the running engine over its control
//! socket, and works on the approvals file directly (under the same file
//! lock the engine uses) when no engine runs.

use std::fmt::Write as _;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use nest_core::approvals::ApprovalStore;
use nest_core::control::ControlClient;
use nest_core::engine::{ApprovalsApi, EngineEntry, EngineStatus};
use nest_core::{NestError, Paths};

/// Show the local Nestwork engine
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Show whether the engine runs, its identity, sockets and approvals
    Status,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    match args.command {
        Command::Status => {
            let paths = Paths::from_env()?;
            let status = ControlClient::new(&paths).status().await?;
            print!("{}", render_status(&status));
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// What `engine status` and `daemon` show for the link socket of an engine
/// that has none (Windows until X-W3).
pub const NO_LINK: &str = "none (nest-link is not yet on Windows)";

/// The `engine status` text.
pub fn render_status(s: &EngineStatus) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Engine:       running (pid {}, up {}, nestwork {})",
        s.pid,
        duration(s.uptime_secs),
        s.version
    );
    let _ = writeln!(out, "Fingerprint:  {}", s.fingerprint);
    let _ = writeln!(out, "Control:      {}", s.control_socket.display());
    match &s.link_socket {
        Some(link) => {
            let _ = writeln!(out, "Link:         {}", link.display());
        }
        None => {
            let _ = writeln!(out, "Link:         {NO_LINK}");
        }
    }
    let r = &s.rayfish;
    if r.reachable {
        let machines = r
            .mesh_machines
            .map(|n| format!(", {n} machine(s) on your networks"))
            .unwrap_or_default();
        let version = if r.detail.is_empty() {
            String::new()
        } else {
            format!("daemon {}", clean(&r.detail))
        };
        let _ = writeln!(out, "Rayfish:      reachable ({version}{machines})");
    } else if r.detail.is_empty() {
        let _ = writeln!(out, "Rayfish:      not checked yet");
    } else {
        let _ = writeln!(out, "Rayfish:      not reachable: {}", clean(&r.detail));
    }
    let _ = writeln!(
        out,
        "Machines:     {} approved (`nestwork machines`)",
        s.approved
    );
    let _ = writeln!(
        out,
        "Pending:      {} waiting (`nestwork pending`)",
        s.pending
    );
    out
}

fn duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {}s", s / 60, s % 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, (s % 3600) / 60),
        s => format!("{}d {}h", s / 86_400, (s % 86_400) / 3600),
    }
}

/// Text from the engine socket, safe to print.
pub fn clean(s: &str) -> String {
    nest_core::ray::model::clean_text(s)
}

/// Approval calls on the running engine, or on the file when none runs.
pub struct ApprovalsBackend {
    client: ControlClient,
    offline: ApprovalsApi,
    noted: AtomicBool,
}

impl ApprovalsBackend {
    pub fn from_env() -> anyhow::Result<Self> {
        let paths = Paths::from_env()?;
        Ok(Self {
            client: ControlClient::new(&paths),
            offline: ApprovalsApi::new(ApprovalStore::new(&paths)),
            noted: AtomicBool::new(false),
        })
    }

    /// Ask the engine; if none runs, do the same on the file.
    async fn either<T>(
        &self,
        engine: impl Future<Output = nest_core::Result<T>>,
        offline: impl AsyncFnOnce(&ApprovalsApi) -> nest_core::Result<T>,
    ) -> nest_core::Result<T> {
        match engine.await {
            Err(NestError::EngineUnavailable { .. }) => {
                if !self.noted.swap(true, Ordering::Relaxed) {
                    eprintln!("(engine not running; using the approvals file directly)");
                }
                offline(&self.offline).await
            }
            r => r,
        }
    }

    pub async fn pending(&self) -> nest_core::Result<Vec<EngineEntry>> {
        self.either(self.client.pending(), async |o| o.pending().await)
            .await
    }

    pub async fn machines(&self) -> nest_core::Result<Vec<EngineEntry>> {
        self.either(self.client.machines(), async |o| o.machines().await)
            .await
    }

    pub async fn lookup(&self, fp: &str) -> nest_core::Result<EngineEntry> {
        self.either(self.client.lookup(fp), async |o| o.lookup(fp).await)
            .await
    }

    pub async fn approve(&self, fp: &str, name: Option<&str>) -> nest_core::Result<EngineEntry> {
        self.either(self.client.approve(fp, name), async |o| {
            o.approve(fp, name).await
        })
        .await
    }

    pub async fn deny(&self, fp: &str) -> nest_core::Result<EngineEntry> {
        self.either(self.client.deny(fp), async |o| o.deny(fp).await)
            .await
    }

    pub async fn revoke(&self, fp: &str) -> nest_core::Result<EngineEntry> {
        self.either(self.client.revoke(fp), async |o| o.revoke(fp).await)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nest_core::engine::RayfishState;

    fn status() -> EngineStatus {
        EngineStatus {
            fingerprint: "nest:AAAA-BBBB-CCCC-DDDD-EEEE".into(),
            version: "0.1.0".into(),
            pid: 42,
            uptime_secs: 125,
            control_socket: "/h/run/control.sock".into(),
            link_socket: Some("/h/run/link.sock".into()),
            rayfish: RayfishState::default(),
            approved: 2,
            pending: 1,
        }
    }

    #[test]
    fn status_without_a_link_socket_says_so() {
        let mut s = status();
        s.control_socket = r"\\.\pipe\nestwork-0123456789abcdef0123456789abcdef".into();
        s.link_socket = None;
        let t = render_status(&s);
        assert!(t.contains(r"Control:      \\.\pipe\nestwork-0123"), "{t}");
        assert!(
            t.contains("Link:         none (nest-link is not yet on Windows)"),
            "{t}"
        );
    }

    #[test]
    fn status_text_has_every_field() {
        let mut s = status();
        s.rayfish = RayfishState {
            reachable: false,
            detail: "Rayfish is not running (no daemon at /x)\u{1b}[2J".into(),
            ..RayfishState::default()
        };
        let t = render_status(&s);
        for want in [
            "running (pid 42, up 2m 5s",
            "nest:AAAA-BBBB-CCCC-DDDD-EEEE",
            "/h/run/control.sock",
            "/h/run/link.sock",
            "not reachable: Rayfish is not running",
            "2 approved",
            "1 waiting",
        ] {
            assert!(t.contains(want), "{want:?} missing in\n{t}");
        }
        assert!(!t.contains('\u{1b}'), "{t}");
        s.rayfish = RayfishState {
            reachable: true,
            detail: "0.5.21".into(),
            mesh_machines: Some(3),
            ..RayfishState::default()
        };
        assert!(render_status(&s).contains("reachable (daemon 0.5.21, 3 machine(s)"));
    }
}
