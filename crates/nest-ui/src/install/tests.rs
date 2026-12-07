//! Tests of the root script (run by `/bin/sh` with fake tools), the AppleScript
//! wrapper, the uid checks and the exit-code mapping. No test runs osascript,
//! sudo, the network or Rayfish.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::*;

// ---------------------------------------------------------------------------
// Pins and production text

#[test]
fn pins_are_well_formed_and_match_the_version() {
    for sha in [SHA256_AARCH64, SHA256_X86_64] {
        assert_eq!(sha.len(), 64);
        assert!(
            sha.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }
    let tag = format!("/releases/download/v{RAYFISH_VERSION}/");
    assert!(URL_AARCH64.starts_with("https://github.com/rayfish/rayfish/"));
    assert!(URL_AARCH64.contains(&tag) && URL_AARCH64.ends_with("/ray-macos-aarch64"));
    assert!(URL_X86_64.contains(&tag) && URL_X86_64.ends_with("/ray-macos-x86_64"));
    // Same tag as the ray-proto pin in the root Cargo.toml.
    let cargo = include_str!("../../../../Cargo.toml");
    assert!(cargo.contains(&format!("tag = \"v{RAYFISH_VERSION}\"")));
    for mode in Mode::ALL {
        if matches!(mode, Mode::Install | Mode::Update) {
            assert!(mode.prompt().contains(RAYFISH_VERSION), "{mode:?}");
        }
        assert!(mode.prompt().starts_with("Nestwork "), "{mode:?}");
    }
}

// ---------------------------------------------------------------------------
// RAYFISH_ASSETS (every OS)

/// The asset name Rayfish publishes for (os, arch, libc): its
/// `release_asset_name` (rf:src/update.rs:37-62). Windows: the x64 MSI only
/// (`:38-43`); macOS/Linux: `ray-<os>-<arch>` (`:44-61`), `-musl` for the musl
/// build (`:56-60`, the libc is the binary's, so Linux needs both pins).
fn rayfish_name(os: &str, arch: &str, libc: &str) -> Option<String> {
    match (os, arch, libc) {
        ("windows", "x86_64", "") => Some("ray-windows-x86_64.msi".to_owned()),
        ("macos", "x86_64" | "aarch64", "") => Some(format!("ray-macos-{arch}")),
        ("linux", "x86_64" | "aarch64", "gnu") => Some(format!("ray-linux-{arch}")),
        ("linux", "x86_64" | "aarch64", "musl") => Some(format!("ray-linux-{arch}-musl")),
        _ => None,
    }
}

/// A pin as `RAYFISH_ASSETS` needs it: exactly 64 lowercase hex digits.
fn is_pin(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn asset_names_follow_rayfish_naming() {
    for a in RAYFISH_ASSETS {
        assert_eq!(
            rayfish_name(a.os, a.arch, a.libc).as_deref(),
            Some(a.name),
            "{a:?}"
        );
    }
    // The model rejects what Rayfish does not publish.
    assert_eq!(rayfish_name("windows", "aarch64", ""), None);
    assert_eq!(rayfish_name("linux", "x86_64", ""), None);
    assert_eq!(rayfish_name("macos", "aarch64", "musl"), None);
    // The macOS script's URLs name the table's assets of this release.
    let base = format!("https://github.com/rayfish/rayfish/releases/download/v{RAYFISH_VERSION}/");
    assert_eq!(URL_AARCH64, format!("{base}{}", MACOS_AARCH64.name));
    assert_eq!(URL_X86_64, format!("{base}{}", MACOS_X86_64.name));
}

#[test]
fn asset_hashes_are_64_lowercase_hex() {
    for a in RAYFISH_ASSETS {
        assert!(is_pin(a.sha256), "{a:?}");
    }
    let good = RAYFISH_ASSETS[0].sha256;
    assert!(is_pin(good));
    for bad in [
        good.to_ascii_uppercase(),
        format!("{}A", &good[..63]),
        good[..63].to_owned(),
        format!("{good}0"),
        format!("{}g", &good[..63]),
        format!("{} ", &good[..63]),
        String::new(),
    ] {
        assert!(!is_pin(&bad), "{bad:?}");
    }
    // The macOS script reads its two pins from the table.
    assert_eq!(SHA256_AARCH64, MACOS_AARCH64.sha256);
    assert_eq!(SHA256_X86_64, MACOS_X86_64.sha256);
}

#[test]
fn one_asset_per_os_arch_libc_and_exactly_the_planned_ones() {
    let keys: std::collections::BTreeSet<_> = RAYFISH_ASSETS
        .iter()
        .map(|a| (a.os, a.arch, a.libc))
        .collect();
    assert_eq!(
        keys.len(),
        RAYFISH_ASSETS.len(),
        "duplicate (os, arch, libc)"
    );
    // Plan-xplat §1.1 assets; no Windows arm64 (§10 Q9).
    let planned = std::collections::BTreeSet::from([
        ("macos", "aarch64", ""),
        ("macos", "x86_64", ""),
        ("linux", "x86_64", "gnu"),
        ("linux", "aarch64", "gnu"),
        ("linux", "x86_64", "musl"),
        ("linux", "aarch64", "musl"),
        ("windows", "x86_64", ""),
    ]);
    assert_eq!(keys, planned);
    let names: std::collections::BTreeSet<_> = RAYFISH_ASSETS.iter().map(|a| a.name).collect();
    assert_eq!(names.len(), RAYFISH_ASSETS.len(), "duplicate name");
    // Lookup is exact on all three keys.
    for a in RAYFISH_ASSETS {
        assert_eq!(rayfish_asset(a.os, a.arch, a.libc), Some(a));
    }
    for (os, arch, libc) in [
        ("windows", "aarch64", ""),
        ("linux", "x86_64", ""),
        ("linux", "x86_64", "gnux"),
        ("macos", "aarch64", "gnu"),
        ("mac", "aarch64", ""),
        ("macOS", "aarch64", ""),
        ("macos", "arm64", ""),
    ] {
        assert_eq!(rayfish_asset(os, arch, libc), None, "{os} {arch} {libc}");
    }
}

#[test]
fn rayfish_version_is_the_ray_proto_tag() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let cargo = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = cargo
        .lines()
        .filter(|l| l.trim_start().starts_with("ray-proto "))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let tag = lines[0]
        .split_once("tag = \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(tag, _)| tag)
        .unwrap();
    assert_eq!(tag, format!("v{RAYFISH_VERSION}"));
}

#[test]
fn rayfish_pins_prints_name_sha256_lines() {
    let text = rayfish_pins();
    assert!(text.ends_with('\n'));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), RAYFISH_ASSETS.len());
    for (line, a) in lines.iter().zip(RAYFISH_ASSETS) {
        assert_eq!(*line, format!("{} {}", a.name, a.sha256));
    }
}

#[test]
fn production_script_has_production_constants() {
    let s = root_script();
    for line in [
        "BIN_DIR='/usr/local/bin'\n",
        "FALLBACK_DIR='/Library/Application Support/Nestwork/bin'\n",
        "PLIST='/Library/LaunchDaemons/com.rayfish.vpn.plist'\n",
        "APP_DIR='/Applications/Rayfish.app'\n",
        "SOCKET='/var/run/rayfish.sock'\n",
        "TMP_PARENT='/private/var/tmp'\n",
        "TRUSTED_UIDS='0'\n",
        "CURL='/usr/bin/curl'\n",
        "INSTALL='/usr/bin/install'\n",
        "LS='/bin/ls'\n",
        &format!("SHA256_AARCH64='{SHA256_AARCH64}'\n"),
        &format!("SHA256_X86_64='{SHA256_X86_64}'\n"),
        &format!("URL_AARCH64='{URL_AARCH64}'\n"),
        &format!("URL_X86_64='{URL_X86_64}'\n"),
    ] {
        assert_eq!(s.matches(line).count(), 1, "{line:?}");
    }
    // The tests' override block goes between the header and the body; with an
    // empty one the text is exactly what root runs.
    assert_eq!(script_with(""), s);
    // Each constant is assigned once, in the header, and nothing reads the
    // environment for a value: the body never assigns them.
    let body = SCRIPT_BODY;
    for name in [
        "BIN_DIR=",
        "FALLBACK_DIR=",
        "PLIST=",
        "TRUSTED_UIDS=",
        "CURL=",
        "SHA256_AARCH64=",
        "URL_AARCH64=",
    ] {
        assert!(!body.contains(name), "body assigns {name}");
    }
    assert!(
        !body.contains(":-") && !body.contains(":="),
        "no defaults from env"
    );
}

// ---------------------------------------------------------------------------
// AppleScript wrapper and argv

/// Undo `applescript_literal`.
fn unescape(lit: &str) -> String {
    let mut out = String::new();
    let mut chars = lit.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(c @ ('\\' | '"')) => out.push(c),
            other => panic!("bad escape {other:?}"),
        }
    }
    out
}

/// The string literal after `quoted form of "` in the AppleScript.
fn embedded_script(program: &str) -> String {
    let start = program.find("quoted form of \"").unwrap() + "quoted form of \"".len();
    let rest = &program[start..];
    let mut end = 0;
    let bytes = rest.as_bytes();
    while end < bytes.len() {
        match bytes[end] {
            b'\\' => end += 2,
            b'"' => break,
            _ => end += 1,
        }
    }
    unescape(&rest[..end])
}

#[test]
fn argv_is_the_constant_program_then_uid_and_mode_only() {
    for mode in Mode::ALL {
        let uid = Uid::checked(501, 501).unwrap();
        let args = osascript_args(uid, mode);
        assert_eq!(
            args,
            [
                "-e".to_owned(),
                applescript(mode),
                "501".to_owned(),
                mode.word().to_owned()
            ]
        );
        // The program is the same for every uid: nothing of the request is in it.
        let other = Uid::checked(777, 777).unwrap();
        assert_eq!(osascript_args(other, mode)[1], args[1]);
        assert!(!args[1].contains("501"));
    }
    assert_eq!(
        Mode::ALL.map(Mode::word),
        ["install", "update", "grant", "start"]
    );
}

#[test]
fn applescript_embeds_the_exact_root_script_and_passes_argv_quoted() {
    let program = applescript(Mode::Install);
    assert_eq!(embedded_script(&program), root_script());
    // No raw line break inside the literal: the do shell script line is one line.
    let line = program
        .lines()
        .find(|l| l.contains("do shell script"))
        .unwrap();
    assert!(
        line.contains(
            "/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME=/var/root /bin/sh -c "
        )
    );
    assert!(
        line.contains("quoted form of (item 1 of argv) & \" \" & quoted form of (item 2 of argv)")
    );
    assert!(line.contains("with administrator privileges"));
    assert!(line.contains(&format!("with prompt \"{}\"", Mode::Install.prompt())));
    assert!(program.starts_with("on run argv\n"));
    assert!(program.contains("on error errMsg number errNum"));
    // argv is used nowhere else.
    assert_eq!(program.matches("argv").count(), 4);
}

#[test]
fn deadlines_leave_room_for_the_dialog_and_a_slow_line() {
    // Changing these is a decision (review S-M3 r1): the dialog alone may take
    // a minute; the download may take up to curl's 240 s.
    assert_eq!(Mode::Install.deadline(), Duration::from_secs(360));
    assert_eq!(Mode::Update.deadline(), Duration::from_secs(360));
    assert_eq!(Mode::Grant.deadline(), Duration::from_secs(180));
    assert_eq!(Mode::Start.deadline(), Duration::from_secs(180));
    // curl's own limits sit inside the install deadline with time to spare
    // for `ray install` (30 s) and the dialog.
    let body = SCRIPT_BODY;
    assert_eq!(
        body.matches("--connect-timeout 15 --max-time 240 ").count(),
        1
    );
    assert!(
        Duration::from_secs(15 + 240 + 30) + Duration::from_secs(60) <= Mode::Install.deadline()
    );
}

#[test]
fn applescript_literal_escapes_quotes_backslashes_and_breaks() {
    let text = "a\"b\\c\nd\te\r'f";
    let lit = applescript_literal(text);
    assert_eq!(lit, "a\\\"b\\\\c\\nd\\te\\r'f");
    assert_eq!(unescape(&lit), text);
}

#[test]
fn uid_zero_non_digit_and_foreign_are_refused() {
    assert!(matches!(
        Uid::checked(0, 0),
        Err(InstallError::InvalidUid(_))
    ));
    assert!(matches!(
        Uid::checked(502, 501),
        Err(InstallError::InvalidUid(_))
    ));
    assert_eq!(Uid::checked(501, 501).unwrap().get(), 501);
    for bad in [
        "",
        "0",
        "00",
        "0501",
        "-1",
        "+501",
        "5O1",
        "501 ",
        " 501",
        "501\n",
        "4294967296",
        "１",
    ] {
        assert!(
            matches!(Uid::parse(bad, 501), Err(InstallError::InvalidUid(_))),
            "{bad:?}"
        );
    }
    assert!(matches!(
        Uid::parse("502", 501),
        Err(InstallError::InvalidUid(_))
    ));
    assert_eq!(Uid::parse("501", 501).unwrap().get(), 501);
}

// ---------------------------------------------------------------------------
// Outcome mapping

fn out(status: &str, msg: &str) -> Vec<u8> {
    format!("{STATUS_PREFIX}{status}\n{msg}").into_bytes()
}

#[test]
fn statuses_map_to_typed_errors() {
    assert_eq!(
        outcome(&out("0", "nestwork-setup: done"), b""),
        Ok("nestwork-setup: done".into())
    );
    for (status, want) in [
        ("-128", InstallError::Cancelled),
        ("-60005", InstallError::Cancelled),
        ("-60006", InstallError::Cancelled),
        ("10", InstallError::HashMismatch),
        ("11", InstallError::UnsafeDir),
        ("12", InstallError::DownloadFailed),
        ("15", InstallError::UnsafeBinary),
        ("16", InstallError::NotInstalled),
        ("18", InstallError::UnsupportedArch),
        ("19", InstallError::AppPresent),
    ] {
        assert_eq!(outcome(&out(status, "x"), b""), Err(want), "{status}");
    }
    assert_eq!(
        outcome(&out("13", "nestwork-setup: Rayfish did not start"), b""),
        Err(InstallError::DaemonDidNotStart {
            detail: "nestwork-setup: Rayfish did not start".into()
        })
    );
    assert!(matches!(
        outcome(&out("14", "e"), b""),
        Err(InstallError::OperatorFailed { .. })
    ));
    assert!(matches!(
        outcome(&out("20", "e"), b""),
        Err(InstallError::InstallFailed { .. })
    ));
    assert_eq!(
        outcome(&out("127", "sh: x: not found"), b""),
        Err(InstallError::Failed {
            code: Some(127),
            detail: "sh: x: not found".into()
        })
    );
    let text = InstallError::DaemonDidNotStart {
        detail: String::new(),
    }
    .to_string();
    assert!(text.contains("/var/log/rayfish.log"), "{text}");
    assert_eq!(InstallError::Cancelled.to_string(), "Nothing was changed.");
}

#[test]
fn cancel_without_status_line_and_garbage_are_handled() {
    assert_eq!(
        outcome(b"", b"0:120: execution error: User canceled. (-128)\n"),
        Err(InstallError::Cancelled)
    );
    assert!(matches!(
        outcome(b"hello\n", b"boom"),
        Err(InstallError::Failed { code: None, .. })
    ));
    assert!(matches!(
        outcome(b"nestwork-status x\n", b""),
        Err(InstallError::Failed { code: None, .. })
    ));
    assert!(matches!(
        outcome(b"", b""),
        Err(InstallError::Failed { code: None, .. })
    ));
}

#[test]
fn detail_is_a_short_clean_tail() {
    let long = format!("{}\nlast\x1b[31m line\n", "line\n".repeat(50));
    let Err(InstallError::OperatorFailed { detail }) = outcome(&out("14", &long), b"") else {
        panic!()
    };
    assert_eq!(detail, "line; line; line; last?[31m line");
    let huge = "y".repeat(10_000);
    let Err(InstallError::OperatorFailed { detail }) = outcome(&out("14", &huge), b"") else {
        panic!()
    };
    assert!(detail.chars().count() <= DETAIL_CHARS + 1);
}

// ---------------------------------------------------------------------------
// The root script under /bin/sh, with fake tools

/// Production header, test assignments, production body.
pub(super) fn script_with(overrides: &str) -> String {
    format!("{}{overrides}{SCRIPT_BODY}", script_header())
}

/// Appends `<name> [arg] [arg]...` to $FAKE_LOG.
const LOG_LINE: &str =
    r#"{ printf '%s' "$NAME"; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$FAKE_LOG""#;

fn fake(name: &str, body: &str) -> String {
    format!("#!/bin/sh\nNAME={name}\n{LOG_LINE}\n{body}\n")
}

/// The fake tools: (file name, script).
fn fake_tools() -> Vec<(&'static str, String)> {
    vec![
        (
            "curl",
            fake(
                "curl",
                r#"[ -n "${FAKE_CURL_FAIL:-}" ] && exit 6
prev=''; dest=''
for a in "$@"; do [ "$prev" = -o ] && dest=$a; prev=$a; done
cp "$FAKE_PAYLOAD" "$dest""#,
            ),
        ),
        (
            "shasum",
            fake(
                "shasum",
                r#"for a in "$@"; do f=$a; done
printf '%s  %s\n' "$FAKE_SHA" "$f""#,
            ),
        ),
        (
            "install",
            fake(
                "install",
                r#"[ -n "${FAKE_INSTALL_FAIL:-}" ] && exit 1
prev=''; last=''
for a in "$@"; do prev=$last; last=$a; done
if [ "$1" = -d ]; then mkdir -m 0755 "$last"; chmod 0755 "$last"; exit; fi
cp "$prev" "$last" && chmod 0755 "$last""#,
            ),
        ),
        ("uname", "#!/bin/sh\necho \"${FAKE_UNAME:-arm64}\"\n".into()),
        ("sysctl", "#!/bin/sh\necho \"${FAKE_ARM64-1}\"\n".into()),
        (
            "plutil",
            fake("plutil", r#"printf '%s\n' "$FAKE_PLIST_PROGRAM""#),
        ),
        ("launchctl", fake("launchctl", "exit 0")),
        // `ls` that reports uid 4242 for the one path in $FAKE_LS_FOREIGN:
        // a directory owned by another user, which a test cannot create.
        (
            "ls",
            r#"#!/bin/sh
last=''; for a in "$@"; do last=$a; done
if [ -n "${FAKE_LS_FOREIGN:-}" ] && [ "$last" = "$FAKE_LS_FOREIGN" ]; then
  "$REAL_LS" "$@" | sed 's/^\([^ ]*  *[^ ]*  *\)[0-9][0-9]*/\14242/'
else
  exec "$REAL_LS" "$@"
fi
"#
            .into(),
        ),
        // What the fake curl "downloads": a fake `ray` that logs its path and args.
        (
            "ray-payload",
            r#"#!/bin/sh
{ printf '%s' "$0"; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$FAKE_LOG"
case ${1:-} in
  install) [ -n "${FAKE_RAY_INSTALL_FAIL:-}" ] && { echo 'rayfish service was started but the daemon never became reachable.' >&2; exit 1; } ;;
  set-operator) [ -n "${FAKE_RAY_OPERATOR_FAIL:-}" ] && { echo 'error: permission denied' >&2; exit 1; } ;;
esac
exit 0
"#
            .into(),
        ),
    ]
}

fn real_tool(name: &str) -> String {
    for dir in ["/usr/bin", "/bin"] {
        let p = format!("{dir}/{name}");
        if Path::new(&p).exists() {
            return p;
        }
    }
    panic!("no {name} in /usr/bin or /bin");
}

/// The rule the script applies to each directory, in Rust: no symlink, owner
/// in `trusted`, not group/other-writable.
fn chain_is_safe(dir: &Path, trusted: &[u32]) -> bool {
    dir.ancestors().all(|p| {
        std::fs::symlink_metadata(p).is_ok_and(|m| {
            !m.file_type().is_symlink() && trusted.contains(&m.uid()) && m.mode() & 0o022 == 0
        })
    })
}

/// A directory whose whole chain from / passes the script's check, so the
/// sandbox can live under it: the user temp dir on macOS
/// (/private/var/folders/..), else $HOME (Linux /tmp is world-writable).
fn safe_parent(me: u32) -> PathBuf {
    let candidates = [
        Some(std::env::temp_dir()),
        std::env::var_os("HOME").map(PathBuf::from),
    ];
    for c in candidates.into_iter().flatten() {
        if let Ok(c) = c.canonicalize()
            && chain_is_safe(&c, &[0, me])
        {
            return c;
        }
    }
    panic!(
        "no temp parent whose directories are all owned by root or this user and not group/other-writable"
    );
}

fn my_uid() -> u32 {
    let f = tempfile::tempfile().unwrap();
    f.metadata().unwrap().uid()
}

fn mkdirs(p: &Path) {
    std::fs::create_dir_all(p).unwrap();
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

struct Sandbox {
    _dir: tempfile::TempDir,
    me: u32,
    base: PathBuf,
    fakes: PathBuf,
    log: PathBuf,
}

struct Run {
    code: i32,
    log: Vec<String>,
    stderr: String,
}

impl Sandbox {
    /// A fake root: `<base>/usr/local` and `<base>/Library/{Application
    /// Support,LaunchDaemons}` (0755), `<base>/private/var/tmp`, fake tools.
    fn new() -> Self {
        let me = my_uid();
        let dir = tempfile::Builder::new()
            .prefix("nw-sm3-")
            .tempdir_in(safe_parent(me))
            .unwrap();
        chmod(dir.path(), 0o755);
        let base = dir.path().join("root");
        let fakes = dir.path().join("fakes");
        for d in [
            base.join("usr/local"),
            base.join("Library/Application Support"),
            base.join("Library/LaunchDaemons"),
            base.join("private/var/tmp"),
            fakes.clone(),
        ] {
            mkdirs(&d);
        }
        for d in [
            base.clone(),
            base.join("usr"),
            base.join("usr/local"),
            base.join("Library"),
            base.join("Library/Application Support"),
            base.join("Library/LaunchDaemons"),
            base.join("private"),
            base.join("private/var"),
            base.join("private/var/tmp"),
            fakes.clone(),
        ] {
            chmod(&d, 0o755);
        }
        for (name, text) in fake_tools() {
            let p = fakes.join(name);
            std::fs::write(&p, text).unwrap();
            chmod(&p, 0o755);
        }
        let log = dir.path().join("log");
        assert!(!dir.path().to_string_lossy().contains('\''));
        Sandbox {
            _dir: dir,
            me,
            base,
            fakes,
            log,
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.base.join(rel)
    }

    fn s(&self, rel: &str) -> String {
        self.p(rel).to_string_lossy().into_owned()
    }

    /// `fake_ls`: the `ls` that remaps one owner (slower: one more shell per check).
    fn overrides(&self, fake_ls: bool) -> String {
        let f = |n: &str| self.fakes.join(n).to_string_lossy().into_owned();
        format!(
            "# --- test overrides ---
BIN_DIR='{bin}'
FALLBACK_DIR='{fallback}'
PLIST='{plist}'
APP_DIR='{app}'
SOCKET='{sock}'
TMP_PARENT='{tmp}'
TRUSTED_UIDS='0 {me}'
START_WAIT=1
CURL='{curl}'
SHASUM='{shasum}'
INSTALL='{install}'
LS='{ls}'
MKTEMP='{mktemp}'
RM='{rm}'
UNAME='{uname}'
SYSCTL='{sysctl}'
PLUTIL='{plutil}'
LAUNCHCTL='{launchctl}'
SLEEP='{sleep}'
",
            bin = self.s("usr/local/bin"),
            fallback = self.s("Library/Application Support/Nestwork/bin"),
            plist = self.s("Library/LaunchDaemons/com.rayfish.vpn.plist"),
            app = self.s("Applications/Rayfish.app"),
            sock = self.s("rayfish.sock"),
            tmp = self.s("private/var/tmp"),
            me = self.me,
            curl = f("curl"),
            shasum = f("shasum"),
            install = f("install"),
            ls = if fake_ls { f("ls") } else { real_tool("ls") },
            mktemp = real_tool("mktemp"),
            rm = real_tool("rm"),
            uname = f("uname"),
            sysctl = f("sysctl"),
            plutil = f("plutil"),
            launchctl = f("launchctl"),
            sleep = real_tool("sleep"),
        )
    }

    /// Run the script with `args`, a clean environment and `env` for the fakes.
    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        let _ = std::fs::remove_file(&self.log);
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(script_with(
                &self.overrides(env.iter().any(|(k, _)| *k == "FAKE_LS_FOREIGN")),
            ))
            .arg("nestwork-setup")
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("FAKE_LOG", &self.log)
            .env("FAKE_PAYLOAD", self.fakes.join("ray-payload"))
            .env("FAKE_SHA", SHA256_AARCH64)
            .env("REAL_LS", real_tool("ls"));
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        let tmp_prefix = format!("{}/nestwork-ray.", self.s("private/var/tmp"));
        let log = std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| normalize(l, &tmp_prefix, &self.base.to_string_lossy()))
            .collect();
        Run {
            code: out.status.code().unwrap_or(-1),
            log,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn tmp_is_empty(&self) -> bool {
        std::fs::read_dir(self.p("private/var/tmp"))
            .unwrap()
            .count()
            == 0
    }

    /// A plist (0644) and the program it names (written from the fake payload).
    fn installed(&self, program_rel: &str, program_mode: u32) -> String {
        let plist = self.p("Library/LaunchDaemons/com.rayfish.vpn.plist");
        std::fs::write(&plist, "<plist/>").unwrap();
        chmod(&plist, 0o644);
        let prog = self.p(program_rel);
        mkdirs(prog.parent().unwrap());
        chmod(prog.parent().unwrap(), 0o755);
        std::fs::copy(self.fakes.join("ray-payload"), &prog).unwrap();
        chmod(&prog, program_mode);
        prog.to_string_lossy().into_owned()
    }
}

/// `<base>` and the random temp dir name replaced by fixed markers.
fn normalize(line: &str, tmp_prefix: &str, base: &str) -> String {
    let mut line = line.to_owned();
    while let Some(i) = line.find(tmp_prefix) {
        let end = i + tmp_prefix.len() + 6;
        line.replace_range(i..end.min(line.len()), "<tmp>");
    }
    line.replace(base, "<base>")
}

const INSTALL_S: &str = "install [-S] [-o] [root] [-g] [wheel] [-m] [0755] [<tmp>/ray]";
const INSTALL_D: &str = "install [-d] [-o] [root] [-g] [wheel] [-m] [0755]";

fn curl_line(url: &str) -> String {
    format!(
        "curl [-fsSL] [--proto] [=https] [--proto-redir] [=https] [--tlsv1.2] [--connect-timeout] [15] [--max-time] [240] [-o] [<tmp>/ray] [{url}]"
    )
}

#[test]
fn install_happy_path_runs_each_step_in_order() {
    let sb = Sandbox::new();
    let run = sb.run(&["501", "install"], &[]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(
        run.log,
        [
            curl_line(URL_AARCH64),
            "shasum [-a] [256] [<tmp>/ray]".to_owned(),
            format!("{INSTALL_D} [<base>/usr/local/bin]"),
            format!("{INSTALL_S} [<base>/usr/local/bin/ray]"),
            "<base>/usr/local/bin/ray [install]".to_owned(),
            "<base>/usr/local/bin/ray [set-operator] [501]".to_owned(),
        ]
    );
    let ray = sb.p("usr/local/bin/ray");
    assert_eq!(std::fs::metadata(&ray).unwrap().mode() & 0o777, 0o755);
    assert!(sb.tmp_is_empty(), "temp dir left behind");
    assert!(
        run.stderr.ends_with("nestwork-setup: done\n"),
        "{}",
        run.stderr
    );
}

#[test]
fn update_does_the_same_and_intel_gets_the_intel_asset() {
    let sb = Sandbox::new();
    mkdirs(&sb.p("usr/local/bin"));
    chmod(&sb.p("usr/local/bin"), 0o755);
    let run = sb.run(
        &["501", "update"],
        &[
            ("FAKE_UNAME", "x86_64"),
            ("FAKE_ARM64", ""),
            ("FAKE_SHA", SHA256_X86_64),
        ],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.log[0], curl_line(URL_X86_64));
    // Existing safe /usr/local/bin: no install -d.
    assert_eq!(
        run.log[2],
        format!("{INSTALL_S} [<base>/usr/local/bin/ray]")
    );
    assert_eq!(run.log[3], "<base>/usr/local/bin/ray [install]");
    // Rosetta: sysctl says arm64 hardware although uname says x86_64.
    let run = sb.run(
        &["501", "update"],
        &[("FAKE_UNAME", "x86_64"), ("FAKE_ARM64", "1")],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.log[0], curl_line(URL_AARCH64));
}

#[test]
fn hash_mismatch_installs_nothing_and_removes_the_download() {
    let sb = Sandbox::new();
    let run = sb.run(&["501", "install"], &[("FAKE_SHA", SHA256_X86_64)]);
    assert_eq!(run.code, 10, "{}", run.stderr);
    assert_eq!(run.log.len(), 2, "{:?}", run.log); // curl, shasum; nothing after
    assert!(!sb.p("usr/local/bin").exists());
    assert!(!sb.p("Library/Application Support/Nestwork").exists());
    assert!(sb.tmp_is_empty());
    assert!(run.stderr.contains("did not match the pinned SHA-256"));
}

#[test]
fn download_failure_installs_nothing_and_removes_the_temp_dir() {
    let sb = Sandbox::new();
    let run = sb.run(&["501", "install"], &[("FAKE_CURL_FAIL", "1")]);
    assert_eq!(run.code, 12, "{}", run.stderr);
    assert_eq!(run.log, [curl_line(URL_AARCH64)]);
    assert!(!sb.p("usr/local/bin").exists());
    assert!(sb.tmp_is_empty());
}

fn assert_fallback_used(sb: &Sandbox, run: &Run, created: &[&str]) {
    assert_eq!(run.code, 0, "{}", run.stderr);
    let fb = "<base>/Library/Application Support/Nestwork/bin";
    let mut want: Vec<String> = vec![
        curl_line(URL_AARCH64),
        "shasum [-a] [256] [<tmp>/ray]".to_owned(),
    ];
    want.extend(created.iter().map(|c| format!("{INSTALL_D} [{c}]")));
    want.extend([
        format!("{INSTALL_S} [{fb}/ray]"),
        format!("{fb}/ray [install]"),
        format!("{fb}/ray [set-operator] [501]"),
    ]);
    assert_eq!(run.log, want);
    assert!(!sb.p("usr/local/bin/ray").exists());
    assert!(sb.tmp_is_empty());
}

#[test]
fn group_writable_usr_local_bin_falls_back() {
    let sb = Sandbox::new();
    mkdirs(&sb.p("usr/local/bin"));
    chmod(&sb.p("usr/local/bin"), 0o775);
    let run = sb.run(&["501", "install"], &[]);
    assert_fallback_used(
        &sb,
        &run,
        &[
            "<base>/Library/Application Support/Nestwork",
            "<base>/Library/Application Support/Nestwork/bin",
        ],
    );
}

#[test]
fn other_writable_usr_local_bin_falls_back() {
    let sb = Sandbox::new();
    mkdirs(&sb.p("usr/local/bin"));
    chmod(&sb.p("usr/local/bin"), 0o757);
    let run = sb.run(&["501", "install"], &[]);
    assert_fallback_used(
        &sb,
        &run,
        &[
            "<base>/Library/Application Support/Nestwork",
            "<base>/Library/Application Support/Nestwork/bin",
        ],
    );
}

#[test]
fn user_owned_usr_local_bin_falls_back() {
    let sb = Sandbox::new();
    mkdirs(&sb.p("usr/local/bin"));
    chmod(&sb.p("usr/local/bin"), 0o755);
    let foreign = sb.s("usr/local/bin");
    let run = sb.run(&["501", "install"], &[("FAKE_LS_FOREIGN", &foreign)]);
    assert_fallback_used(
        &sb,
        &run,
        &[
            "<base>/Library/Application Support/Nestwork",
            "<base>/Library/Application Support/Nestwork/bin",
        ],
    );
}

#[test]
fn user_owned_usr_local_is_not_written_into() {
    // Homebrew on Intel: /usr/local itself user-owned, bin missing. The script
    // must not create bin there.
    let sb = Sandbox::new();
    let foreign = sb.s("usr/local");
    let run = sb.run(&["501", "install"], &[("FAKE_LS_FOREIGN", &foreign)]);
    assert_fallback_used(
        &sb,
        &run,
        &[
            "<base>/Library/Application Support/Nestwork",
            "<base>/Library/Application Support/Nestwork/bin",
        ],
    );
    assert!(!sb.p("usr/local/bin").exists());
}

#[test]
fn existing_safe_fallback_dir_is_reused() {
    let sb = Sandbox::new();
    mkdirs(&sb.p("usr/local/bin"));
    chmod(&sb.p("usr/local/bin"), 0o775);
    for d in [
        "Library/Application Support/Nestwork",
        "Library/Application Support/Nestwork/bin",
    ] {
        mkdirs(&sb.p(d));
        chmod(&sb.p(d), 0o755);
    }
    let run = sb.run(&["501", "install"], &[]);
    assert_fallback_used(&sb, &run, &[]);
}

#[test]
fn unsafe_fallback_component_refuses_and_installs_nothing() {
    for (bad, mode) in [
        ("Library/Application Support", 0o775),
        ("Library", 0o777),
        ("Library/Application Support/Nestwork", 0o775),
    ] {
        let sb = Sandbox::new();
        mkdirs(&sb.p("usr/local/bin"));
        chmod(&sb.p("usr/local/bin"), 0o775);
        mkdirs(&sb.p(bad));
        chmod(&sb.p(bad), mode);
        let run = sb.run(&["501", "install"], &[]);
        assert_eq!(run.code, 11, "{bad}: {}", run.stderr);
        assert!(
            !run.log.iter().any(|l| l.starts_with("install [-S]")),
            "{bad}: {:?}",
            run.log
        );
        assert!(!run.log.iter().any(|l| l.contains("/ray [")), "{bad}");
        assert!(
            !sb.p("Library/Application Support/Nestwork/bin").exists(),
            "{bad}"
        );
        assert!(sb.tmp_is_empty(), "{bad}");
    }
}

#[test]
fn symlinked_component_is_unsafe() {
    // /usr/local/bin a symlink to a safe dir: refused, fallback used.
    let sb = Sandbox::new();
    let real = sb.p("usr/real-bin");
    mkdirs(&real);
    chmod(&real, 0o755);
    std::os::unix::fs::symlink(&real, sb.p("usr/local/bin")).unwrap();
    let run = sb.run(&["501", "install"], &[]);
    assert_fallback_used(
        &sb,
        &run,
        &[
            "<base>/Library/Application Support/Nestwork",
            "<base>/Library/Application Support/Nestwork/bin",
        ],
    );
    assert!(!real.join("ray").exists());
}

#[test]
fn a_directory_in_the_way_is_refused() {
    let sb = Sandbox::new();
    for d in ["usr/local/bin", "usr/local/bin/ray"] {
        mkdirs(&sb.p(d));
        chmod(&sb.p(d), 0o755);
    }
    let run = sb.run(&["501", "install"], &[]);
    assert_eq!(run.code, 20, "{}", run.stderr);
    assert!(!run.log.iter().any(|l| l.starts_with("install [-S]")));
    assert!(sb.tmp_is_empty());
}

#[test]
fn ray_install_failing_is_daemon_did_not_start() {
    let sb = Sandbox::new();
    let run = sb.run(&["501", "install"], &[("FAKE_RAY_INSTALL_FAIL", "1")]);
    assert_eq!(run.code, 13, "{}", run.stderr);
    assert_eq!(
        run.log.last().unwrap(),
        "<base>/usr/local/bin/ray [install]"
    );
    assert!(run.stderr.contains("/var/log/rayfish.log"));
    assert!(sb.tmp_is_empty());
}

#[test]
fn set_operator_failing_is_its_own_status() {
    let sb = Sandbox::new();
    let run = sb.run(&["501", "install"], &[("FAKE_RAY_OPERATOR_FAIL", "1")]);
    assert_eq!(run.code, 14, "{}", run.stderr);
    assert_eq!(
        run.log.last().unwrap(),
        "<base>/usr/local/bin/ray [set-operator] [501]"
    );
}

#[test]
fn rayfish_app_present_refuses_before_download() {
    let sb = Sandbox::new();
    mkdirs(&sb.p("Applications/Rayfish.app"));
    for mode in ["install", "update"] {
        let run = sb.run(&["501", mode], &[]);
        assert_eq!(run.code, 19, "{}", run.stderr);
        assert!(run.log.is_empty(), "{:?}", run.log);
    }
}

#[test]
fn unsupported_arch_refuses_before_download() {
    let sb = Sandbox::new();
    let run = sb.run(
        &["501", "install"],
        &[("FAKE_UNAME", "ppc"), ("FAKE_ARM64", "")],
    );
    assert_eq!(run.code, 18, "{}", run.stderr);
    assert!(run.log.is_empty());
}

#[test]
fn bad_arguments_are_refused_before_anything_runs() {
    let sb = Sandbox::new();
    sb.installed("usr/local/bin/ray", 0o755);
    for args in [
        &["0", "install"][..],
        &["abc", "install"],
        &["0501", "grant"],
        &["-1", "grant"],
        &["501 ", "grant"],
        &["12345678901", "grant"],
        &["501", "rm"],
        &["501", ""],
        &["501", "grant; id"],
        &["501"],
        &["501", "grant", "extra"],
        &[],
    ] {
        let run = sb.run(args, &[]);
        assert_eq!(run.code, 17, "{args:?}: {}", run.stderr);
        assert!(run.log.is_empty(), "{args:?}: {:?}", run.log);
    }
}

#[test]
fn grant_runs_set_operator_with_the_plist_program() {
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o755);
    let run = sb.run(&["501", "grant"], &[("FAKE_PLIST_PROGRAM", &prog)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(
        run.log,
        [
            "plutil [-extract] [ProgramArguments.0] [raw] [-o] [-] [<base>/Library/LaunchDaemons/com.rayfish.vpn.plist]",
            "<base>/usr/local/bin/ray [set-operator] [501]",
        ]
    );
}

#[test]
fn grant_refuses_a_group_or_other_writable_program() {
    for mode in [0o775, 0o757, 0o777] {
        let sb = Sandbox::new();
        let prog = sb.installed("usr/local/bin/ray", mode);
        let run = sb.run(&["501", "grant"], &[("FAKE_PLIST_PROGRAM", &prog)]);
        assert_eq!(run.code, 15, "{mode:o}: {}", run.stderr);
        assert!(
            !run.log.iter().any(|l| l.contains("set-operator")),
            "{mode:o}"
        );
    }
}

#[test]
fn grant_refuses_a_program_in_an_unsafe_dir_or_a_symlink_or_a_relative_path() {
    // Writable parent dir: the program could be swapped.
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o755);
    chmod(&sb.p("usr/local/bin"), 0o775);
    let run = sb.run(&["501", "grant"], &[("FAKE_PLIST_PROGRAM", &prog)]);
    assert_eq!(run.code, 15, "{}", run.stderr);

    // Symlink to a safe program.
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray-real", 0o755);
    let link = sb.p("usr/local/bin/ray");
    std::os::unix::fs::symlink(&prog, &link).unwrap();
    let run = sb.run(
        &["501", "grant"],
        &[("FAKE_PLIST_PROGRAM", &link.to_string_lossy())],
    );
    assert_eq!(run.code, 15, "{}", run.stderr);

    // Not absolute, or with `..`.
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o755);
    let dotdot = format!("{}/../bin/ray", sb.s("usr/local/bin"));
    for p in ["ray", "usr/local/bin/ray", &dotdot, ""] {
        let run = sb.run(&["501", "grant"], &[("FAKE_PLIST_PROGRAM", p)]);
        assert_eq!(run.code, 15, "{p:?}: {}", run.stderr);
        assert!(!run.log.iter().any(|l| l.contains("set-operator")), "{p:?}");
    }
    let _ = prog;
}

#[test]
fn grant_refuses_an_unsafe_plist_without_reading_it() {
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o755);
    chmod(&sb.p("Library/LaunchDaemons/com.rayfish.vpn.plist"), 0o664);
    let run = sb.run(&["501", "grant"], &[("FAKE_PLIST_PROGRAM", &prog)]);
    assert_eq!(run.code, 15, "{}", run.stderr);
    assert!(run.log.is_empty(), "{:?}", run.log);
}

#[test]
fn grant_and_start_without_a_plist_are_not_installed() {
    let sb = Sandbox::new();
    for mode in ["grant", "start"] {
        let run = sb.run(&["501", mode], &[]);
        assert_eq!(run.code, 16, "{mode}: {}", run.stderr);
        assert!(run.log.is_empty());
    }
}

#[test]
fn grant_set_operator_failing_is_operator_failed() {
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o755);
    let run = sb.run(
        &["501", "grant"],
        &[
            ("FAKE_PLIST_PROGRAM", &prog),
            ("FAKE_RAY_OPERATOR_FAIL", "1"),
        ],
    );
    assert_eq!(run.code, 14, "{}", run.stderr);
}

#[test]
fn start_loads_the_plist_and_waits_for_the_socket() {
    let sb = Sandbox::new();
    let prog = sb.installed("Library/Application Support/Nestwork/bin/ray", 0o755);
    chmod(&sb.p("Library/Application Support/Nestwork"), 0o755);
    let _sock = std::os::unix::net::UnixListener::bind(sb.p("rayfish.sock")).unwrap();
    let run = sb.run(&["501", "start"], &[("FAKE_PLIST_PROGRAM", &prog)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(
        run.log[1],
        "launchctl [load] [-w] [<base>/Library/LaunchDaemons/com.rayfish.vpn.plist]"
    );
    assert_eq!(run.log.len(), 2);
}

#[test]
fn start_without_a_socket_is_daemon_did_not_start() {
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o755);
    let run = sb.run(&["501", "start"], &[("FAKE_PLIST_PROGRAM", &prog)]);
    assert_eq!(run.code, 13, "{}", run.stderr);
    assert!(run.stderr.contains("/var/log/rayfish.log"));
}

#[test]
fn start_refuses_an_unsafe_program() {
    let sb = Sandbox::new();
    let prog = sb.installed("usr/local/bin/ray", 0o775);
    let run = sb.run(&["501", "start"], &[("FAKE_PLIST_PROGRAM", &prog)]);
    assert_eq!(run.code, 15, "{}", run.stderr);
    assert!(!run.log.iter().any(|l| l.starts_with("launchctl")));
}

#[test]
fn script_exit_codes_match_the_rust_mapping() {
    // Every `fail <n>` in the body is a code the mapping knows.
    let known = [
        code::HASH_MISMATCH,
        code::UNSAFE_DIR,
        code::DOWNLOAD_FAILED,
        code::DAEMON_DID_NOT_START,
        code::OPERATOR_FAILED,
        code::UNSAFE_BINARY,
        code::NOT_INSTALLED,
        code::BAD_ARGS,
        code::UNSUPPORTED_ARCH,
        code::APP_PRESENT,
        code::INSTALL_FAILED,
    ];
    let mut seen = 0;
    for part in SCRIPT_BODY.split("fail ").skip(1) {
        let n: String = part.chars().take_while(char::is_ascii_digit).collect();
        if n.is_empty() {
            continue; // `fail()` definition
        }
        let n: i64 = n.parse().unwrap();
        assert!(known.contains(&n), "unknown fail code {n}");
        seen += 1;
    }
    assert!(seen >= known.len());
}
