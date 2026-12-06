//! `nestwork pending`. Slice S6.

use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use nest_core::engine::EngineEntry;

use super::engine::{ApprovalsBackend, clean};
use super::peers::table;

/// List engines that asked to connect and wait for your approval
#[derive(Debug, clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    let backend = ApprovalsBackend::from_env()?;
    let entries = backend.pending().await?;
    print!("{}", render(&entries, unix_now()));
    Ok(ExitCode::SUCCESS)
}

/// The `pending` text.
pub fn render(entries: &[EngineEntry], now: u64) -> String {
    if entries.is_empty() {
        return "No engines are waiting for approval.\n".to_owned();
    }
    let mut rows = vec![
        ["FINGERPRINT", "CLAIMED NAME", "FIRST SEEN", "LAST SEEN"]
            .map(String::from)
            .to_vec(),
    ];
    for e in entries {
        rows.push(vec![
            e.fingerprint.clone(),
            claimed(&e.name),
            when(e.first_seen, now),
            when(e.last_seen, now),
        ]);
    }
    let mut out = table(&rows);
    out.push_str(
        "\nNames are what the other machine claims; check the fingerprint on that machine \
         (`nestwork engine status`).\nApprove one with `nestwork approve <fingerprint>`.\n",
    );
    out
}

/// A claimed name as a quoted label (never bare: it is the other machine's text).
pub fn claimed(name: &str) -> String {
    if name.is_empty() {
        "(none)".to_owned()
    } else {
        format!("{:?}", clean(name))
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `2026-12-07 10:04 UTC (3m ago)`; `unknown` for 0.
pub fn when(unix: u64, now: u64) -> String {
    if unix == 0 {
        return "unknown".to_owned();
    }
    let ago = now.saturating_sub(unix);
    let ago = match ago {
        s if s < 60 => "just now".to_owned(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    };
    format!("{} ({ago})", utc(unix))
}

/// `YYYY-MM-DD HH:MM UTC` (proleptic Gregorian; Howard Hinnant's civil_from_days).
pub fn utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nest_core::engine::EntryState;

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(utc(1_796_643_840), "2026-12-07 11:44 UTC");
    }

    #[test]
    fn table_labels_claimed_names_and_escapes_them() {
        let e = EngineEntry {
            fingerprint: "nest:AAAA-BBBB-CCCC-DDDD-EEEE".into(),
            state: EntryState::Pending,
            name: "lap\"top".into(),
            name_is_claimed: true,
            endpoint_id: String::new(),
            first_seen: 1_000,
            last_seen: 1_000,
            approved_at: 0,
            denied_at: 0,
        };
        let t = render(&[e], 1_200);
        assert!(t.contains("CLAIMED NAME"), "{t}");
        assert!(t.contains(r#""lap\"top""#), "{t}");
        assert!(t.contains("(3m ago)"), "{t}");
        assert_eq!(render(&[], 0), "No engines are waiting for approval.\n");
    }
}
