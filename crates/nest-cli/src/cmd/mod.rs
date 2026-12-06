//! One file per subcommand. Each file owns its `Args` (clap) and `run`;
//! slices edit only their own file. The subcommand list lives in `main.rs`
//! and is fixed by slice S0.

use std::fmt;
use std::process::ExitCode;

use nest_core::NestError;

pub mod approve;
pub mod cat;
pub mod clip;
pub mod daemon;
pub mod deny;
pub mod engine;
pub mod exec;
pub mod forward;
pub mod invite;
pub mod join;
pub mod ls;
pub mod machines;
pub mod peers;
pub mod pending;
pub mod ping;
pub mod requests;
pub mod revoke;
pub mod services;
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

pub fn not_implemented(command: &'static str) -> anyhow::Result<ExitCode> {
    Err(NotImplemented(command).into())
}

/// Exit code for an error returned by a command.
pub fn exit_code(err: &anyhow::Error) -> ExitCode {
    let code = if err.is::<NotImplemented>() {
        exit::USAGE
    } else if let Some(e) = err.downcast_ref::<NestError>() {
        match e {
            NestError::RayUnavailable { .. } => exit::UNAVAILABLE,
            _ => exit::FAILURE,
        }
    } else {
        exit::FAILURE
    };
    ExitCode::from(code)
}
