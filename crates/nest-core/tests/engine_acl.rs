//! A running Windows engine's private files carry Nestwork's protected DACL
//! (slice X-W6), read back with Windows' own tooling (`Get-Acl`, as
//! `SecurityIdentifier`s), so the check does not rely on Nestwork's own
//! parser. No admin, no network.

#![cfg(windows)]

use std::ffi::OsStr;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use nest_core::control::ControlClient;
use nest_testkit::two_engines::TestEngine;
use tokio::process::Command;

/// Every child gets this long; then it is killed and the test fails.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);

/// `%SystemRoot%\System32\<rel>`.
fn system32(rel: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot");
    Path::new(&root).join("System32").join(rel)
}

/// Run `cmd` to completion within [`CHILD_DEADLINE`] (killed on timeout),
/// without blocking the runtime the engine is on.
async fn run(mut cmd: Command) -> Output {
    cmd.kill_on_drop(true).stdin(std::process::Stdio::null());
    let out = tokio::time::timeout(CHILD_DEADLINE, cmd.output())
        .await
        .unwrap_or_else(|_| panic!("{cmd:?} took longer than {CHILD_DEADLINE:?}"))
        .unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// One allow or deny rule of a DACL, as Windows reports it.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone)]
struct Rule {
    sid: String,
    /// `FileSystemRights` as a number (`FullControl` = 0x1F01FF).
    rights: u32,
    /// `InheritanceFlags`: 1 container, 2 object.
    inheritance: u32,
    /// `PropagationFlags`: 1 no-propagate, 2 inherit-only.
    propagation: u32,
    /// `AccessControlType`: 0 allow, 1 deny.
    kind: u32,
    inherited: bool,
}

/// What Windows says about `path`: this user's SID, the owner's SID,
/// whether the DACL is protected, and every rule (explicit and inherited),
/// all as SID strings: never SDDL text, which prints some well-known
/// accounts (the built-in Administrator, `LA`) as aliases.
#[derive(Debug)]
struct Security {
    me: String,
    owner: String,
    protected: bool,
    rules: Vec<Rule>,
}

async fn security(path: &Path) -> Security {
    const SCRIPT: &str = "\
        $ErrorActionPreference = 'Stop'; \
        $sid = [System.Security.Principal.SecurityIdentifier]; \
        $a = Get-Acl -LiteralPath $env:NW_ACL_PATH; \
        [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
        $a.GetOwner($sid).Value; \
        $a.AreAccessRulesProtected; \
        foreach ($r in $a.GetAccessRules($true, $true, $sid)) { \
            '{0} {1} {2} {3} {4} {5}' -f $r.IdentityReference.Value, \
                [int]$r.FileSystemRights, [int]$r.InheritanceFlags, \
                [int]$r.PropagationFlags, [int]$r.AccessControlType, $r.IsInherited \
        }";
    let mut cmd = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"));
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        // The path goes in through the environment: no quoting.
        .env("NW_ACL_PATH", path);
    let out = run(cmd).await;
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut next = || {
        lines
            .next()
            .unwrap_or_else(|| panic!("short output: {text}"))
    };
    let me = next().to_owned();
    let owner = next().to_owned();
    let protected = match next() {
        "True" => true,
        "False" => false,
        other => panic!("AreAccessRulesProtected: {other}"),
    };
    let mut rules: Vec<Rule> = lines
        .map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            assert_eq!(f.len(), 6, "{l}");
            let n = |s: &str| -> u32 { s.parse::<i64>().unwrap() as u32 };
            Rule {
                sid: f[0].to_owned(),
                rights: n(f[1]),
                inheritance: n(f[2]),
                propagation: n(f[3]),
                kind: n(f[4]),
                inherited: f[5] == "True",
            }
        })
        .collect();
    rules.sort();
    Security {
        me,
        owner,
        protected,
        rules,
    }
}

/// `FullControl`, as Nestwork grants it (`FILE_ALL_ACCESS`).
const FULL: u32 = 0x001F_01FF;
const SYSTEM: &str = "S-1-5-18";

/// The rules Nestwork gives a file (`inheritance` 0) or a dir (`(OI)(CI)`,
/// 3): full control for `me` and SYSTEM, allow, explicit.
fn expected_rules(me: &str, inheritance: u32) -> Vec<Rule> {
    let mut v: Vec<Rule> = [me, SYSTEM]
        .into_iter()
        .map(|sid| Rule {
            sid: sid.to_owned(),
            rights: FULL,
            inheritance,
            propagation: 0,
            kind: 0,
            inherited: false,
        })
        .collect();
    v.sort();
    v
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
    for (path, inheritance) in [
        (record.clone(), 0),
        (paths.identity_key(), 0),
        (paths.engine_lock(), 0),
        (paths.run_dir(), 3),
        (paths.home().to_path_buf(), 3),
    ] {
        let s = security(&path).await;
        let what = format!("{}: {s:?}", path.display());
        assert_eq!(s.owner, s.me, "{what}");
        assert!(s.protected, "{what}");
        assert_eq!(s.rules, expected_rules(&s.me, inheritance), "{what}");
    }
    // The client reads the record through the check and is served.
    ControlClient::new(&paths).status().await.unwrap();

    // Loosened: the client refuses the record before using it.
    let mut icacls = Command::new(system32("icacls.exe"));
    icacls
        .arg(&record)
        .args([OsStr::new("/grant"), OsStr::new("*S-1-1-0:R")]);
    run(icacls).await;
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
