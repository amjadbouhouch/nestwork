//! `nestwork cat`. Slice S4.
//!
//! Output rules (the file is hostile input):
//! - stdout is a terminal: a binary file (NUL in the first 8 KiB) is refused
//!   unless `--binary`; text is shown with control characters and bidi
//!   controls escaped (`\x1b`, `\u{202e}`), keeping newlines, tabs and CRLF.
//! - stdout is a pipe or file, or `--binary` is given: the bytes, unchanged.
//! - At most `--max` bytes (default 1 MiB). If the file is longer, the first
//!   `--max` bytes are written, stderr says it was truncated, and the exit
//!   code is 1, so a script never takes a cut file for a whole one.
//! - Any failure while reading (session dropped, timeout) prints nothing.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use nest_core::files::{self, escape_text, is_unsafe_char};

use super::{exit, remote};

/// Largest `--max` (the file is held in memory before it is written).
const MAX_MAX: u64 = 256 << 20;

/// Print a file from a peer
///
/// PATH is `<peer>:<path>`; `~` and relative paths start at your home
/// folder there. Exits 1 if the file was longer than --max (the first
/// --max bytes are still written).
#[derive(Debug, clap::Args)]
pub struct Args {
    /// `<peer>:<path>`, e.g. `desktop:notes.md`
    #[arg(value_parser = remote::parse_target)]
    pub target: remote::Target,
    /// Print at most this many bytes (up to 256 MiB)
    #[arg(long, default_value_t = files::DEFAULT_MAX_BYTES,
          value_parser = clap::value_parser!(u64).range(0..=MAX_MAX))]
    pub max: u64,
    /// Write binary files to a terminal too, and print text unescaped
    #[arg(long)]
    pub binary: bool,
    /// Login user on the peer (default: per-peer config, else your user name)
    #[arg(short, long)]
    pub user: Option<String>,
}

/// What to do with the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Write the bytes unchanged.
    Raw,
    /// Write text with unsafe characters escaped.
    Escaped,
    /// Refuse: binary to a terminal without `--binary`.
    Refuse,
}

pub fn decide(stdout_is_terminal: bool, is_binary: bool, binary_flag: bool) -> Output {
    match (stdout_is_terminal, binary_flag, is_binary) {
        (false, _, _) | (true, true, _) => Output::Raw,
        (true, false, true) => Output::Refuse,
        (true, false, false) => Output::Escaped,
    }
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let target = remote::resolve(&args.target).await?;
    let session = remote::connect(&target.peer, args.user.as_deref()).await?;
    let sftp = files::Sftp::start(&session).await?;
    let content = sftp.read(&target.path, args.max).await?;
    drop(sftp);
    let _ = session.close().await;

    let shown_path = escape_text(&content.path);
    let bytes = match decide(
        std::io::stdout().is_terminal(),
        content.is_binary,
        args.binary,
    ) {
        Output::Refuse => anyhow::bail!(
            "{shown_path} looks like a binary file; not printing it to a terminal \
             (use --binary, or redirect to a file)"
        ),
        Output::Raw => content.bytes,
        Output::Escaped => terminal_text(&content.bytes).into_bytes(),
    };
    let mut out = std::io::stdout().lock();
    match out.write_all(&bytes).and_then(|()| out.flush()) {
        Ok(()) => {}
        // `nestwork cat x:f | head`: the reader left; not our error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(ExitCode::SUCCESS),
        Err(e) => return Err(e.into()),
    }
    drop(out);
    if content.truncated {
        let size = content
            .size
            .map_or_else(String::new, |s| format!(" of {s}"));
        eprintln!(
            "nestwork: output truncated: first {} bytes{size} of {shown_path}; raise --max to see more",
            args.max
        );
        return Ok(ExitCode::from(exit::FAILURE));
    }
    Ok(ExitCode::SUCCESS)
}

/// Text for a terminal: invalid UTF-8 shown as U+FFFD; `\n`, `\t` and
/// `\r\n` kept; every other unsafe character escaped like file names.
pub fn terminal_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\r' if chars.peek() == Some(&'\n') => out.push(c),
            c if is_unsafe_char(c) => out.push_str(&escape_text(&c.to_string())),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_to_terminal_is_refused_unless_flagged() {
        assert_eq!(decide(true, true, false), Output::Refuse);
        assert_eq!(decide(true, true, true), Output::Raw);
        assert_eq!(decide(true, false, false), Output::Escaped);
        assert_eq!(decide(true, false, true), Output::Raw);
        assert_eq!(decide(false, true, false), Output::Raw);
        assert_eq!(decide(false, false, false), Output::Raw);
    }

    #[test]
    fn terminal_text_escapes_controls_keeps_layout() {
        assert_eq!(terminal_text(b"a\tb\r\nc\n"), "a\tb\r\nc\n");
        assert_eq!(terminal_text(b"\x1b[2Jx\ry"), "\\x1b[2Jx\\ry");
        assert_eq!(
            terminal_text("\u{202E}abc\u{9b}".as_bytes()),
            "\\u{202e}abc\\u{009b}"
        );
        assert_eq!(terminal_text(b"bad \xff"), "bad \u{FFFD}");
        // Backslashes in text stay as they are (only names need reversibility).
        assert_eq!(terminal_text(b"C:\\path"), "C:\\path");
    }
}
