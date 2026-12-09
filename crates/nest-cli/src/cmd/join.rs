//! `nestwork join`: the invite code comes from standard input only. Slice S2.
//!
//! The code is checked locally before anything is sent; it never appears in
//! output, errors or logs.
//!
//! Once joined, the network is opened to its machines (slice L2,
//! plan-lan-access §2.3): `RayAdmin::open_network`, as `nestwork open`
//! does, with the same texts. A join that worked but could not open prints
//! "Joined …", the reason and what to do (the retry when a retry can help,
//! the rename step for a name Nestwork refuses), and does not exit 0: 3
//! when Rayfish stopped, else 1. A queued join has no network name yet:
//! nothing is opened, the output says how. Once open, a few lines say when
//! this computer's own firewall may still stop the machines (slice L5).

use std::io::{BufRead, IsTerminal, Read, Write};
use std::process::ExitCode;

use anyhow::Context;
use nest_core::NestError;
use nest_core::ray::model::clean_name;
use nest_core::ray::mutate::{InviteCode, JoinOptions, JoinOutcome, OpenOutcome, RayAdmin};

use super::open::{host_firewall_after_open, render_open_after};

/// Join a network with an invite code
///
/// The code is read from standard input (paste it when asked, or pipe it in),
/// never from the command line: there every local user could see it in `ps`,
/// and it would stay in your shell history.
///
/// Then the network is opened to its machines: they can reach every service
/// on this machine that listens on the network, as on a home Wi-Fi
/// (`nestwork close` undoes it). Services that listen only on 127.0.0.1
/// (localhost) stay private. Needs operator rights on the Rayfish daemon
/// (`sudo ray set-operator $USER` once per machine).
///
/// Exit codes: 0 joined (and opened, or asked to wait for a coordinator);
/// joined but not opened: 3 when Rayfish stopped, else 1.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Local name for the network on this machine
    #[arg(long)]
    pub name: Option<String>,
    /// Hostname to ask for on the network
    #[arg(long)]
    pub hostname: Option<String>,
}

/// Longest line read from standard input.
const MAX_STDIN_BYTES: u64 = 1024;

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let raw = tokio::task::spawn_blocking(read_code)
        .await
        .context("reading the invite code")??;
    let code = InviteCode::parse(&raw)?;
    drop(raw);
    let admin = RayAdmin::from_env();
    let outcome = admin
        .join(
            &code,
            JoinOptions {
                name: args.name,
                hostname: args.hostname,
            },
        )
        .await?;
    print!("{}", render(&outcome));
    let JoinOutcome::Joined { network, my_ipv6 } = &outcome else {
        return Ok(ExitCode::SUCCESS);
    };
    let opened = admin.open_network(network, false).await;
    let lead = format!("joined {:?}", clean_name(network));
    let (stdout, error) = render_open_after(&lead, network, &opened, true);
    print!("{stdout}");
    match error {
        // Open (opened now or already): say if this computer's own firewall
        // may still stop the machines.
        None => {
            let mesh = my_ipv6.parse().ok();
            print!("{}", host_firewall_after_open(&admin, mesh).await);
            Ok(ExitCode::SUCCESS)
        }
        // Joined, not opened: a half-done command never exits 0.
        Some(e) => {
            eprintln!("nestwork: {e}");
            Ok(ExitCode::from(open_failure_code(&opened)))
        }
    }
}

/// Exit code of a join whose open did not happen: the usual mapping of the
/// open's error (Rayfish not running → 3, operator rights → 1), except that
/// a name Nestwork refuses is not a usage error of this command (the
/// coordinator chose the name): 1. Blocked by a deny rule: 1.
pub fn open_failure_code(opened: &nest_core::Result<OpenOutcome>) -> u8 {
    match opened {
        Err(NestError::Usage(_)) | Ok(_) => super::exit::FAILURE,
        Err(e) => super::nest_error_code(e),
    }
}

/// One line from standard input, bounded; prompts on a terminal.
fn read_code() -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("Paste the invite code: ");
        let _ = std::io::stderr().flush();
    }
    let mut line = Vec::new();
    stdin
        .lock()
        .take(MAX_STDIN_BYTES)
        .read_until(b'\n', &mut line)
        .context("reading the invite code from standard input")?;
    decode_line(&line)
}

/// Text of one standard input line: UTF-8 (a UTF-8 byte order mark is left
/// for [`InviteCode::parse`], which ignores it), or UTF-16 when the line
/// starts with a UTF-16 byte order mark (a file that Windows PowerShell 5.1
/// wrote with `>`, then redirected with `<`). Errors never quote the input.
fn decode_line(bytes: &[u8]) -> anyhow::Result<String> {
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| unit([pair[0], pair[1]]))
            .collect();
        String::from_utf16(&units)
            .map_err(|_| anyhow::anyhow!("the invite code on standard input is not valid UTF-16"))
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8(bytes.to_vec()).map_err(|_| {
            anyhow::anyhow!("the invite code on standard input is not UTF-8 or UTF-16 text")
        }),
    }
}

pub fn render(outcome: &JoinOutcome) -> String {
    match outcome {
        JoinOutcome::Joined { network, my_ipv6 } => format!(
            "Joined {:?}. This machine's mesh address there is {my_ipv6}.\n\
             Run `nestwork peers` to see the other machines.\n",
            clean_name(network)
        ),
        JoinOutcome::Queued { message } => format!(
            "Join requested: {message}\n\
             A coordinator of the network must accept it (`nestwork requests list` there).\n\
             Then, to let the machines on it reach every service here, run \
             `nestwork open <network>` (`nestwork status` shows its name).\n"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_but_not_opened_exits_3_when_rayfish_stopped_else_1() {
        let stopped = Err(NestError::RayUnavailable {
            socket: "/var/run/rayfish.sock".into(),
        });
        assert_eq!(open_failure_code(&stopped), 3);
        let not_operator = Err(NestError::RayPermission {
            hint: "sudo ray set-operator".into(),
        });
        assert_eq!(open_failure_code(&not_operator), 1);
        // The coordinator chose the name: not this command's usage error.
        let bad_name = Err(NestError::Usage("invalid network name".into()));
        assert_eq!(open_failure_code(&bad_name), 1);
        assert_eq!(
            open_failure_code(&Ok(OpenOutcome::BlockedByDeny(vec![]))),
            1
        );
    }

    #[test]
    fn stdin_line_is_utf8_or_utf16_with_a_byte_order_mark() {
        assert_eq!(decode_line(b"abc\n").unwrap(), "abc\n");
        // A UTF-8 BOM stays; InviteCode::parse ignores it.
        assert_eq!(
            decode_line(b"\xEF\xBB\xBFabc\r\n").unwrap(),
            "\u{feff}abc\r\n"
        );
        // UTF-16 LE as read up to the first b'\n' (its 0x00 stays unread).
        let le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("abc\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_line(&le[..le.len() - 1]).unwrap(), "abc\r");
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("abc\n".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_line(&be).unwrap(), "abc\n");
        // Errors never quote the input.
        let err = decode_line(b"secret\xFF\n").unwrap_err().to_string();
        assert!(!err.contains("secret"), "{err}");
        let lone_surrogate = [0xFF, 0xFE, 0x00, 0xD8];
        assert!(decode_line(&lone_surrogate).is_err());
    }
}
