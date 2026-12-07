//! `nestwork peers [--json]`. Slice S1.
//!
//! Also home of the small text-table and JSON writers that `status` shares
//! (no JSON crate is pinned; the output shape is tiny and fixed).

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::model::clean_name;
use nest_core::ray::{Machine, Online, Overview, RayClient};

/// List machines on your networks with online state
///
/// One row per machine, even when it shares several networks with you.
/// State: online = live link now; unknown = no live link, presumed reachable
/// (`nestwork ping` checks); offline = the last reach attempt failed.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Print JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let overview = RayClient::from_env().overview().await?;
    let out = if args.json {
        render_json(&overview)
    } else {
        render_text(&overview)
    };
    print!("{out}");
    Ok(ExitCode::SUCCESS)
}

pub const NO_NETWORKS: &str =
    "No networks yet. Create one with `ray create` or join one with an invite code.\n";

/// The `peers` table.
pub fn render_text(o: &Overview) -> String {
    if o.networks.is_empty() {
        return NO_NETWORKS.to_owned();
    }
    if o.machines.is_empty() {
        return "No other machines on your networks yet.\n".to_owned();
    }
    let mut rows = vec![
        ["NAME", "STATE", "LINK", "RTT", "NETWORKS", "ID", "NOTES"]
            .map(String::from)
            .to_vec(),
    ];
    for m in &o.machines {
        rows.push(vec![
            m.display_name(),
            m.state.to_string(),
            m.conn.map_or("-".into(), |c| c.to_string()),
            m.rtt_ms.map_or("-".into(), |r| format!("{r:.1}ms")),
            m.network_names()
                .iter()
                .map(|n| clean_name(n))
                .collect::<Vec<_>>()
                .join(", "),
            m.short_id.clone(),
            notes(m),
        ]);
    }
    let mut out = table(&rows);
    if o.machines.iter().any(|m| m.state == Online::Unknown) {
        out.push_str(
            "\nunknown = no live link right now, presumed reachable; `nestwork ping <name>` checks.\n",
        );
    }
    out
}

fn notes(m: &Machine) -> String {
    let mut notes = Vec::new();
    if m.is_coordinator {
        notes.push("coordinator");
    }
    if m.own_device {
        notes.push("your device");
    }
    if m.incompatible {
        notes.push("INCOMPATIBLE: run `ray update` on it");
    }
    notes.join(", ")
}

/// Left-aligned columns separated by two spaces; no trailing spaces.
pub fn table(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|s| s.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (c, cell) in row.iter().enumerate() {
            let _ = write!(line, "{cell:<width$}  ", width = widths[c]);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `peers --json`: `{"machines": [...]}`, pretty-printed, stable key order.
/// Strings are cleaned of control characters but not cut to the display cap.
pub fn render_json(o: &Overview) -> String {
    let machines = o.machines.iter().map(machine_json).collect();
    let mut out = String::new();
    Json::Obj(vec![("machines", Json::Arr(machines))]).write(&mut out, 0);
    out.push('\n');
    out
}

fn machine_json(m: &Machine) -> Json {
    let opt_str = |s: Option<String>| s.map_or(Json::Null, Json::Str);
    Json::Obj(vec![
        ("name", Json::Str(m.name().to_owned())),
        ("hostname", opt_str(m.hostname.clone())),
        ("endpoint_id", Json::Str(m.endpoint_id.clone())),
        ("short_id", Json::Str(m.short_id.clone())),
        ("state", Json::Str(m.state.to_string())),
        ("conn", opt_str(m.conn.map(|c| c.to_string()))),
        ("rtt_ms", m.rtt_ms.map_or(Json::Null, Json::Num)),
        (
            "networks",
            Json::Arr(
                m.networks
                    .iter()
                    .map(|n| {
                        Json::Obj(vec![
                            ("name", Json::Str(n.name.clone())),
                            ("ipv6", Json::Str(n.ipv6.to_string())),
                            ("coordinator", Json::Bool(n.is_coordinator)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("coordinator", Json::Bool(m.is_coordinator)),
        ("own_device", Json::Bool(m.own_device)),
        ("incompatible", Json::Bool(m.incompatible)),
    ])
}

/// Minimal JSON value with a pretty printer (2-space indent). The one JSON
/// writer of the CLI (`peers`, `status`, `ls`). Strings are ASCII-only (see
/// [`write_json_str`]), so peer-supplied text is inert on a terminal.
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    /// Exact integer (sizes, times, modes): no float rounding.
    Int(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

impl Json {
    pub fn write(&self, out: &mut String, indent: usize) {
        let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n(' ', n));
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) if n.is_finite() => {
                let _ = write!(out, "{n}");
            }
            Json::Num(_) => out.push_str("null"),
            Json::Int(n) => {
                let _ = write!(out, "{n}");
            }
            Json::Str(s) => write_json_str(out, s),
            Json::Arr(items) if items.is_empty() => out.push_str("[]"),
            Json::Arr(items) => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    pad(out, indent + 2);
                    item.write(out, indent + 2);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                pad(out, indent);
                out.push(']');
            }
            Json::Obj(fields) if fields.is_empty() => out.push_str("{}"),
            Json::Obj(fields) => {
                out.push_str("{\n");
                for (i, (k, v)) in fields.iter().enumerate() {
                    pad(out, indent + 2);
                    write_json_str(out, k);
                    out.push_str(": ");
                    v.write(out, indent + 2);
                    out.push_str(if i + 1 < fields.len() { ",\n" } else { "\n" });
                }
                pad(out, indent);
                out.push('}');
            }
        }
    }
}

/// JSON string with every character outside printable ASCII written as
/// `\uXXXX` (UTF-16 surrogate pairs above U+FFFF): exact for a JSON parser,
/// and inert on a terminal (no raw controls, escapes or bidi characters).
pub fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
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

    #[test]
    fn json_escapes_and_nests() {
        let mut out = String::new();
        Json::Obj(vec![
            ("s", Json::Str("a\"b\\c\u{1}\n".into())),
            ("n", Json::Num(12.5)),
            ("i", Json::Num(3.0)),
            ("nan", Json::Num(f64::NAN)),
            ("e", Json::Arr(vec![])),
            ("u", Json::Str("\u{202E}é\u{1F600}\u{7f}".into())),
            ("big", Json::Int(u64::MAX)),
            ("a", Json::Arr(vec![Json::Null, Json::Bool(true)])),
        ])
        .write(&mut out, 0);
        assert_eq!(
            out,
            "{\n  \"s\": \"a\\\"b\\\\c\\u0001\\n\",\n  \"n\": 12.5,\n  \"i\": 3,\n  \"nan\": null,\n  \"e\": [],\n  \"u\": \"\\u202e\\u00e9\\ud83d\\ude00\\u007f\",\n  \"big\": 18446744073709551615,\n  \"a\": [\n    null,\n    true\n  ]\n}"
        );
    }

    #[test]
    fn table_pads_by_chars_and_trims() {
        let rows = vec![
            vec!["A".to_string(), "B".to_string(), "".to_string()],
            vec!["café".to_string(), "x".to_string(), "".to_string()],
        ];
        assert_eq!(table(&rows), "A     B\ncafé  x\n");
    }
}
