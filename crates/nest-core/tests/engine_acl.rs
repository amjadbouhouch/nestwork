//! A running Windows engine's private files carry Nestwork's protected DACL
//! (slice X-W6), read back with Windows' own tooling (`Get-Acl`'s SDDL), so
//! the check does not rely on Nestwork's own parser. No admin, no network.

#![cfg(windows)]

use std::path::Path;
use std::process::Command;

use nest_core::control::ControlClient;
use nest_testkit::two_engines::TestEngine;

/// `(user SID, SDDL of path)` from Windows PowerShell (absolute path), as
/// this user. The path goes in through the environment: no quoting.
fn sddl(path: &Path) -> (String, String) {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let ps = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let out = Command::new(ps)
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(
            "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
             (Get-Acl -LiteralPath $env:NW_ACL_PATH).Sddl",
        )
        .env("NW_ACL_PATH", path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let me = lines.next().unwrap().to_owned();
    let sddl = lines.next().unwrap().to_owned();
    (me, sddl)
}

/// The owner and DACL parts of an SDDL string (the group is the creator's
/// default, not set by Nestwork).
fn owner_and_dacl(sddl: &str) -> (&str, &str) {
    let owner = sddl
        .strip_prefix("O:")
        .and_then(|s| s.split_once("G:"))
        .map(|(o, _)| o)
        .unwrap_or_else(|| panic!("no owner in {sddl}"));
    let dacl = sddl
        .split_once("D:")
        .map(|(_, d)| d)
        .unwrap_or_else(|| panic!("no DACL in {sddl}"));
    (owner, dacl)
}

/// A DACL's flags (`P` = protected) and its ACEs as a sorted list: `Get-Acl`
/// may list allow ACEs in another order than they are stored, and for
/// allow-only ACLs the order does not change who gets in.
fn normalized(dacl: &str) -> (String, Vec<String>) {
    let (flags, aces) = dacl.split_at(dacl.find('(').unwrap_or(dacl.len()));
    let mut aces: Vec<String> = aces.split_inclusive(')').map(str::to_owned).collect();
    aces.sort();
    (flags.to_owned(), aces)
}

/// `run/control.pipe` (written and read through `private_fs` by X-W1), the
/// engine's other files and its dirs: owned by the user, protected DACL with
/// exactly the user and SYSTEM; the client reads the record and is served.
/// Loosened, the record is refused with the fix.
#[tokio::test]
async fn running_engine_files_have_the_protected_dacl() {
    let e = TestEngine::start("a").await.unwrap();
    let paths = e.paths().clone();
    let record = paths.control_pipe();
    for (path, dacl_of) in [
        (record.clone(), "P(A;;FA;;;{me})(A;;FA;;;SY)"),
        (paths.identity_key(), "P(A;;FA;;;{me})(A;;FA;;;SY)"),
        (paths.engine_lock(), "P(A;;FA;;;{me})(A;;FA;;;SY)"),
        (paths.run_dir(), "P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)"),
        (
            paths.home().to_path_buf(),
            "P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)",
        ),
    ] {
        let (me, sddl) = sddl(&path);
        let (owner, dacl) = owner_and_dacl(&sddl);
        assert_eq!(owner, me, "{}: {sddl}", path.display());
        assert_eq!(
            normalized(dacl),
            normalized(&dacl_of.replace("{me}", &me)),
            "{}: {sddl}",
            path.display()
        );
    }
    // The client reads the record through the check and is served.
    ControlClient::new(&paths).status().await.unwrap();

    // Loosened: the client refuses the record before using it.
    let root = std::env::var_os("SystemRoot").unwrap();
    let icacls = Path::new(&root).join(r"System32\icacls.exe");
    let st = Command::new(&icacls)
        .arg(&record)
        .args(["/grant", "*S-1-1-0:R"])
        .output()
        .unwrap()
        .status;
    assert!(st.success());
    let msg = ControlClient::new(&paths)
        .status()
        .await
        .unwrap_err()
        .to_string();
    assert!(msg.contains("control.pipe"), "{msg}");
    assert!(msg.contains("lets other accounts in (S-1-1-0)"), "{msg}");
    assert!(msg.contains("Fix: icacls"), "{msg}");
    e.stop().await;
}
