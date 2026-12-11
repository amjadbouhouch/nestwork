//! One file per subcommand. Each file owns its `Args` (clap) and `run`;
//! slices edit only their own file. The subcommand list lives in `main.rs`
//! and is fixed by slice S0, except by a decision recorded in the CHANGELOG
//! (`open`, `close`: orchestrator decision, L2; `send`, `files`: orchestrator
//! decision, F-1; `rename`: orchestrator decision, R-1; `coordinator`:
//! orchestrator decision, C-1).

use std::fmt;
use std::process::ExitCode;

use nest_core::NestError;

pub mod approve;
pub mod cat;
pub mod clip;
pub mod close;
pub mod coordinator;
pub mod daemon;
pub mod deny;
pub mod engine;
pub mod exec;
pub mod files;
pub mod forward;
pub mod invite;
pub mod join;
pub mod ls;
pub mod machines;
pub mod open;
pub mod peers;
pub mod pending;
pub mod ping;
/// Shared `<peer>:<path>` resolver (S4; reused by S7/S9). Not a subcommand.
pub mod remote;
pub mod rename;
pub mod requests;
pub mod revoke;
pub mod send;
pub mod services;
/// What `shell` and `exec` share (S7). Not a subcommand.
pub mod session;
pub mod share;
pub mod shell;
pub mod ssh_access;
pub mod status;
pub mod trust_reset;
pub mod unshare;

/// Exit codes of `nestwork`. Commands that pass a remote exit status through
/// (`exec`, `shell`) return it as `Ok(ExitCode)` instead.
pub mod exit {
    /// Any error not listed below.
    pub const FAILURE: u8 = 1;
    /// Bad usage (clap uses 2 as well) or a command that is not built yet.
    pub const USAGE: u8 = 2;
    /// A service Nestwork needs is not running (Rayfish daemon, engine).
    pub const UNAVAILABLE: u8 = 3;
}

/// Error of a planned subcommand that has no code yet.
#[derive(Debug)]
pub struct NotImplemented(pub &'static str);

impl fmt::Display for NotImplemented {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`nestwork {}` is not yet implemented", self.0)
    }
}

impl std::error::Error for NotImplemented {}

/// Left-aligned text table: a header row, then `rows`, two spaces between
/// columns, no trailing spaces. Cells must already be cleaned for display.
pub fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (w, c) in widths.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let mut out = String::new();
    let mut line = |cells: &mut dyn Iterator<Item = &str>| {
        let mut l = String::new();
        for (c, w) in cells.zip(&widths) {
            l.push_str(c);
            l.extend(std::iter::repeat_n(' ', w - c.chars().count() + 2));
        }
        out.push_str(l.trim_end());
        out.push('\n');
    };
    line(&mut header.iter().copied());
    for r in rows {
        line(&mut r.iter().map(String::as_str));
    }
    out
}

/// Exit code for an error returned by a command.
pub fn exit_code(err: &anyhow::Error) -> ExitCode {
    let code = if err.is::<NotImplemented>() {
        exit::USAGE
    } else if let Some(e) = err.downcast_ref::<NestError>() {
        nest_error_code(e)
    } else {
        exit::FAILURE
    };
    ExitCode::from(code)
}

/// The exit code of a [`NestError`], as [`exit_code`] maps it.
pub fn nest_error_code(e: &NestError) -> u8 {
    match e {
        NestError::RayUnavailable { .. } | NestError::EngineUnavailable { .. } => exit::UNAVAILABLE,
        // Bad arguments caught before anything was sent; a part this OS
        // does not have yet counts as "not yet implemented".
        NestError::Usage(_) | NestError::InvalidInvite { .. } | NestError::Unsupported(_) => {
            exit::USAGE
        }
        _ => exit::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_implemented_errors_with_message_and_exit_2() {
        let err = anyhow::Error::from(NotImplemented("status"));
        assert_eq!(err.to_string(), "`nestwork status` is not yet implemented");
        assert_eq!(exit_code(&err), ExitCode::from(exit::USAGE));
        assert_eq!(exit::USAGE, 2);
    }

    #[test]
    fn ray_or_engine_unavailable_exit_3() {
        for e in [
            NestError::RayUnavailable {
                socket: "/var/run/rayfish.sock".into(),
            },
            NestError::EngineUnavailable {
                socket: "/h/.nestwork/run/control.sock".into(),
            },
        ] {
            assert_eq!(exit_code(&e.into()), ExitCode::from(3));
        }
    }

    #[test]
    fn usage_errors_exit_2_lookups_exit_1() {
        let usage: anyhow::Error = NestError::Usage("bad flag".into()).into();
        assert_eq!(exit_code(&usage), ExitCode::from(2));
        let invite: anyhow::Error = NestError::InvalidInvite { reason: "empty" }.into();
        assert_eq!(exit_code(&invite), ExitCode::from(2));
        // A part this OS does not have yet (X-W0: the engine on Windows).
        let unsupported: anyhow::Error =
            NestError::Unsupported("the engine is not yet on Windows").into();
        assert_eq!(unsupported.to_string(), "the engine is not yet on Windows");
        assert_eq!(exit_code(&unsupported), ExitCode::from(2));
        let missing: anyhow::Error = NestError::NoMatch("no invite".into()).into();
        assert_eq!(exit_code(&missing), ExitCode::from(1));
    }

    #[test]
    fn table_aligns_without_trailing_spaces() {
        let t = table(
            &["A", "LONG"],
            &[vec!["xyz".into(), "1".into()], vec!["é".into(), "".into()]],
        );
        assert_eq!(t, "A    LONG\nxyz  1\né\n");
    }

    #[test]
    fn other_errors_exit_1() {
        let e: anyhow::Error = NestError::PeerOffline {
            peer: "desktop".into(),
        }
        .into();
        assert_eq!(exit_code(&e), ExitCode::from(1));
        assert_eq!(exit_code(&anyhow::anyhow!("plain")), ExitCode::from(1));
    }
}
