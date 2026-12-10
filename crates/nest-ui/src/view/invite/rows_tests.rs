//! The Add a device page's invite list (M-R7): pure, so it runs on every
//! OS (the rest of the invite tests need the fake Rayfish daemon, Unix only).

use nest_core::ray::mutate::InviteEntry;

use super::{MAX_ROWS, invite_rows};

fn entry(id: &str, status: &str, created: u64, expires: u64) -> InviteEntry {
    InviteEntry {
        id: id.into(),
        status: status.into(),
        created,
        expires,
        redeemer: None,
        hostname: None,
        reusable: false,
    }
}

/// M-R7: only invites whose code still works are listed (the page has no
/// history; `nestwork invite list` keeps it), newest first.
#[test]
fn rows_list_only_unused_invites_newest_first() {
    let now = 1_700_000_000;
    let mut used = entry("a0000002", "redeemed", now - 500, now + 1000);
    used.redeemer = Some("b1b2b3b4b5".into());
    let mut named = entry("a0000005", "pending", now - 100, now + 23 * 3_600 + 59);
    named.hostname = Some("laptop".into());
    let mut reusable = entry("a0000009", "active", now, now + 86_400);
    reusable.reusable = true;
    let entries = vec![
        entry("a0000001", "pending", now - 600, now + 45 * 60),
        used,
        entry("a0000003", "revoked", now - 400, now + 1000),
        entry("a0000004", "expired", now - 300, now - 1),
        named,
        // Lazily expired by our clock (Rayfish said pending a moment ago).
        entry("a0000006", "pending", now - 50, now),
        entry(
            "a0000007",
            "refused: peer\u{1b}[31m too old",
            now - 40,
            now + 3 * 86_400,
        ),
        entry("a0000008", "weird\nstate", now - 30, now + 10),
        reusable,
    ];
    let rows = invite_rows(&entries, now, Some("a0000005"));
    let got: Vec<(&str, &str, &str, bool)> = rows
        .iter()
        .map(|r| {
            (
                r.id.as_str(),
                r.status.as_str(),
                r.detail.as_str(),
                r.current,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "a0000007",
                "Refused: peer?[31m too old",
                "expires in 3 days",
                false
            ),
            ("a0000005", "", "expires in 23 hours", true),
            ("a0000001", "", "expires in 45 minutes", false),
        ]
    );
    assert_eq!(rows[1].hostname.as_deref(), Some("laptop"));
}

#[test]
fn no_rows_when_nothing_is_unused() {
    let now = 1_700_000_000;
    assert!(invite_rows(&[], now, None).is_empty());
    let entries = vec![
        entry("a0000001", "redeemed", now - 10, now + 100),
        entry("a0000002", "revoked", now - 9, now + 100),
        entry("a0000003", "expired", now - 8, now + 100),
        entry("a0000004", "pending", now - 7, now - 1),
    ];
    assert!(invite_rows(&entries, now, Some("a0000004")).is_empty());
}

#[test]
fn rows_are_capped() {
    let entries: Vec<InviteEntry> = (0..(MAX_ROWS as u64 + 20))
        .map(|i| entry(&format!("{i:08x}"), "pending", i, u64::MAX))
        .collect();
    let rows = invite_rows(&entries, 0, None);
    assert_eq!(rows.len(), MAX_ROWS);
    assert_eq!(
        rows[0].id,
        format!("{:08x}", MAX_ROWS as u64 + 19),
        "newest first"
    );
}

/// The filter runs before the cap: many newer used invites never push an
/// older unused one out of the list.
#[test]
fn unused_invites_are_not_pushed_out_by_history() {
    let now = 1_000;
    let mut entries: Vec<InviteEntry> = (0..(MAX_ROWS as u64 * 2))
        .map(|i| entry(&format!("{:08x}", i + 100), "redeemed", now + i, u64::MAX))
        .collect();
    entries.push(entry("00000001", "pending", 1, u64::MAX));
    entries.push(entry("00000002", "pending", 2, u64::MAX));
    let ids: Vec<String> = invite_rows(&entries, now, None)
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, ["00000002", "00000001"]);

    // More unused invites than the cap, oldest first in Rayfish's list:
    // the newest MAX_ROWS are shown.
    let entries: Vec<InviteEntry> = (0..(MAX_ROWS as u64 + 5))
        .map(|i| entry(&format!("{i:08x}"), "pending", i, u64::MAX))
        .chain((0..30u64).map(|i| entry(&format!("{:08x}", i + 500), "revoked", 999 + i, u64::MAX)))
        .collect();
    let rows = invite_rows(&entries, 0, None);
    assert_eq!(rows.len(), MAX_ROWS);
    assert_eq!(rows[0].id, format!("{:08x}", MAX_ROWS as u64 + 4));
    assert_eq!(rows[MAX_ROWS - 1].id, format!("{:08x}", 5));
}
