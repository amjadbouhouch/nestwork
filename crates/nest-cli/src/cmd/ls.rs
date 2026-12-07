//! `nestwork ls`. Slice S4.
//!
//! Text output escapes every name (newlines, escape sequences, bidi
//! controls; see `nest_core::files::escape_text`). `--json` gives the exact
//! names, ASCII-only: every non-ASCII or control character is a `\uXXXX`
//! escape, so the output is safe on a terminal and a JSON parser gets the
//! name back exactly (as far as russh-sftp kept it: non-UTF-8 names are
//! lossy and flagged with `name_lossy`).

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::files::{self, Entry, EntryKind, Listing, escape_text};

use super::remote;

/// List a folder on a peer
///
/// PATH is `<peer>:<path>`. `~`, `~/x`, an empty path and relative paths
/// start at your home folder there; `..` and absolute paths are allowed
/// (your SSH login's rights are the limit). Folders first, then by name.
/// Names that were not valid UTF-8 are shown lossy and marked `[lossy name]`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// `<peer>:<path>`, e.g. `desktop:~/Projects`
    #[arg(value_parser = remote::parse_target)]
    pub target: remote::Target,
    /// Print JSON (exact names, escaped) instead of text
    #[arg(long)]
    pub json: bool,
    /// Login user on the peer (default: per-peer config, else your user name)
    #[arg(short, long)]
    pub user: Option<String>,
    /// Show at most this many entries
    #[arg(long, default_value_t = files::DEFAULT_MAX_ENTRIES as u32,
          value_parser = clap::value_parser!(u32).range(1..=100_000))]
    pub max_entries: u32,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let target = remote::resolve(&args.target).await?;
    let session = remote::connect(&target.peer, args.user.as_deref()).await?;
    let sftp = files::Sftp::start(&session).await?;
    let listing = sftp.list(&target.path, args.max_entries as usize).await?;
    drop(sftp);
    let _ = session.close().await;

    let out = if args.json {
        render_json(&listing)
    } else {
        render_text(&listing)
    };
    print!("{out}");
    if listing.truncated && !args.json {
        eprintln!(
            "nestwork: showing the first {} entries of {}; it has more (raise --max-entries)",
            listing.entries.len(),
            escape_text(&listing.path)
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// One line per entry: `<type+mode> <size> <mtime UTC>  <escaped name>`.
pub fn render_text(l: &Listing) -> String {
    let mut out = String::new();
    for e in &l.entries {
        let size = e.size.map_or_else(|| "-".to_owned(), |s| s.to_string());
        let size = if e.kind == EntryKind::Dir {
            "-".to_owned()
        } else {
            size
        };
        let _ = write!(
            out,
            "{}{} {size:>10}  {}  {}",
            type_char(e.kind),
            mode_string(e.mode),
            e.mtime
                .map_or_else(|| "-               ".to_owned(), fmt_time),
            escape_text(&e.name),
        );
        if e.kind == EntryKind::Dir {
            out.push('/');
        }
        if e.name_lossy {
            out.push_str("  [lossy name]");
        }
        out.push('\n');
    }
    out
}

fn type_char(k: EntryKind) -> char {
    match k {
        EntryKind::Dir => 'd',
        EntryKind::File => '-',
        EntryKind::Symlink => 'l',
        EntryKind::Other => '?',
    }
}

/// `rwxr-xr-x` (with setuid/setgid/sticky letters), `?????????` if unknown.
pub fn mode_string(mode: Option<u32>) -> String {
    let Some(m) = mode else {
        return "?????????".to_owned();
    };
    let bit = |mask: u32, c: char| if m & mask != 0 { c } else { '-' };
    let exec = |x: u32, special: u32, on: char, off: char| match (m & x != 0, m & special != 0) {
        (true, true) => on,
        (false, true) => off,
        (true, false) => 'x',
        (false, false) => '-',
    };
    [
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        exec(0o100, 0o4000, 's', 'S'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        exec(0o010, 0o2000, 's', 'S'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        exec(0o001, 0o1000, 't', 'T'),
    ]
    .iter()
    .collect()
}

/// `YYYY-MM-DD HH:MM` in UTC.
pub fn fmt_time(secs: u32) -> String {
    let secs = i64::from(secs);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (H. Hinnant), proleptic Gregorian.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
}

/// `{"path": …, "truncated": …, "entries": [{name, name_lossy, kind, size, mtime, mode}]}`.
pub fn render_json(l: &Listing) -> String {
    let mut out = String::from("{\n  \"path\": ");
    json_str(&mut out, &l.path);
    let _ = write!(
        out,
        ",\n  \"truncated\": {},\n  \"entries\": [",
        l.truncated
    );
    for (i, e) in l.entries.iter().enumerate() {
        out.push_str(if i == 0 { "\n" } else { ",\n" });
        entry_json(&mut out, e);
    }
    if !l.entries.is_empty() {
        out.push_str("\n  ");
    }
    out.push_str("]\n}\n");
    out
}

fn entry_json(out: &mut String, e: &Entry) {
    let num = |v: Option<u64>| v.map_or_else(|| "null".to_owned(), |n| n.to_string());
    out.push_str("    {\"name\": ");
    json_str(out, &e.name);
    let _ = write!(
        out,
        ", \"name_lossy\": {}, \"kind\": \"{}\", \"size\": {}, \"mtime\": {}, \"mode\": {}}}",
        e.name_lossy,
        e.kind.as_str(),
        num(e.size),
        num(e.mtime.map(u64::from)),
        num(e.mode.map(u64::from)),
    );
}

/// JSON string with every character outside printable ASCII as `\uXXXX`
/// (UTF-16 surrogate pairs above U+FFFF): exact, and inert on a terminal.
pub fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{u:04x}");
                }
            }
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, kind: EntryKind, lossy: bool) -> Entry {
        Entry {
            name: name.into(),
            name_lossy: lossy,
            kind,
            size: Some(12),
            mtime: Some(1_765_100_000),
            mode: Some(0o644),
        }
    }

    #[test]
    fn text_escapes_hostile_names_and_marks_lossy() {
        let l = Listing {
            path: "/h".into(),
            entries: vec![
                e("dir", EntryKind::Dir, false),
                e("a\nb", EntryKind::File, false),
                e("\x1b]0;pwn\x07", EntryKind::File, false),
                e("\u{202E}gnp.exe", EntryKind::File, false),
                e("bad\u{FFFD}", EntryKind::File, true),
                e("link", EntryKind::Symlink, false),
            ],
            truncated: false,
        };
        let out = render_text(&l);
        assert_eq!(out.lines().count(), 6, "{out}");
        assert!(!out.contains('\x1b') && !out.contains('\x07') && !out.contains('\u{202E}'));
        assert!(out.contains("  dir/\n"), "{out}");
        assert!(out.contains("a\\nb\n"), "{out}");
        assert!(out.contains("\\x1b]0;pwn\\x07\n"), "{out}");
        assert!(out.contains("\\u{202e}gnp.exe\n"), "{out}");
        assert!(out.contains("bad\u{FFFD}  [lossy name]\n"), "{out}");
        assert!(
            out.starts_with("drw-r--r--          -  2025-12-07 09:33  dir/"),
            "{out}"
        );
        assert!(out.contains("\nlrw-r--r--         12 "), "{out}");
    }

    #[test]
    fn json_is_ascii_exact_and_parsable_shape() {
        let l = Listing {
            path: "/h/\u{1F600}".into(),
            entries: vec![e("a\n\x1b\u{202E}\"\\é", EntryKind::File, false)],
            truncated: true,
        };
        let out = render_json(&l);
        assert!(out.is_ascii(), "{out}");
        assert!(out.contains("\"path\": \"/h/\\ud83d\\ude00\""), "{out}");
        assert!(
            out.contains("\"name\": \"a\\n\\u001b\\u202e\\\"\\\\\\u00e9\""),
            "{out}"
        );
        assert!(out.contains("\"truncated\": true"), "{out}");
        assert!(
            out.contains("\"kind\": \"file\", \"size\": 12, \"mtime\": 1765100000, \"mode\": 420}")
        );
        let empty = Listing {
            path: "/".into(),
            entries: vec![],
            truncated: false,
        };
        assert_eq!(
            render_json(&empty),
            "{\n  \"path\": \"/\",\n  \"truncated\": false,\n  \"entries\": []\n}\n"
        );
    }

    #[test]
    fn modes_and_times() {
        assert_eq!(mode_string(Some(0o755)), "rwxr-xr-x");
        assert_eq!(mode_string(Some(0o4755)), "rwsr-xr-x");
        assert_eq!(mode_string(Some(0o1777)), "rwxrwxrwt");
        assert_eq!(mode_string(Some(0o2644)), "rw-r-Sr--");
        assert_eq!(mode_string(Some(0)), "---------");
        assert_eq!(mode_string(None), "?????????");
        assert_eq!(fmt_time(0), "1970-01-01 00:00");
        assert_eq!(fmt_time(951_782_400), "2000-02-29 00:00");
        assert_eq!(fmt_time(u32::MAX), "2106-02-07 06:28");
    }
}
