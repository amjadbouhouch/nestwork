//! Tests of the root script (run by `/bin/sh` with fake tools), the AppleScript
//! wrapper, the uid checks and the exit-code mapping. No test runs osascript,
//! sudo, the network or Rayfish.

use std::path::Path;

use nest_core::services::host_fw::{WINDOWS_RULE_REMOVE, WINDOWS_RULE_SCRIPT};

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
// WINDOWS_SCRIPT (the elevated Windows script; run by scripts/install-test.ps1)

/// The one line of `WINDOWS_SCRIPT` that starts with `prefix`.
fn ps_line<'a>(prefix: &str) -> &'a str {
    let lines: Vec<&str> = WINDOWS_SCRIPT
        .lines()
        .filter(|l| l.starts_with(prefix))
        .collect();
    assert_eq!(lines.len(), 1, "{prefix}: {lines:?}");
    lines[0]
}

#[test]
fn windows_script_carries_the_pinned_msi_and_this_rayfish() {
    let msi = rayfish_asset("windows", "x86_64", "").expect("windows pin");
    assert_eq!(
        ps_line("$RayVersion = "),
        format!("$RayVersion = '{RAYFISH_VERSION}'")
    );
    assert_eq!(
        ps_line("$MsiUrl = "),
        format!(
            "$MsiUrl = 'https://github.com/rayfish/rayfish/releases/download/v{RAYFISH_VERSION}/{}'",
            msi.name
        )
    );
    assert_eq!(
        ps_line("$MsiSha256 = "),
        format!("$MsiSha256 = '{}'", msi.sha256)
    );
    assert!(WINDOWS_SCRIPT.starts_with(&format!(
        "# Nestwork: install, update or start Rayfish {RAYFISH_VERSION} on Windows x64"
    )));
}

/// Golden: plain text, nothing to substitute, safe inside install.ps1's
/// single-quoted here-string and in `irm | iex` (ASCII, LF).
#[test]
fn windows_script_is_plain_text_with_no_placeholder() {
    let s = WINDOWS_SCRIPT;
    assert!(s.is_ascii() && !s.contains('\r') && s.ends_with("exit 0\n"));
    assert!(!s.contains("{}"), "format placeholder");
    assert!(
        !s.split('@').skip(1).step_by(2).any(|w| !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')),
        "@PLACEHOLDER@"
    );
    // install.ps1 holds it in @' ... '@: a line starting with '@ would end it.
    assert!(!s.lines().any(|l| l.starts_with("'@")));
    assert_eq!(
        s.lines()
            .filter(|l| *l == "# -- end of constants --")
            .count(),
        1
    );
    assert!(
        s.lines()
            .any(|l| l == "param([string]$Sid, [string]$Mode, [scriptblock]$Rule)")
    );
    // The modes the script accepts are WINDOWS_MODES, and only those.
    let words: Vec<String> = WINDOWS_MODES.iter().map(|w| format!("'{w}'")).collect();
    assert!(
        s.contains(&format!("if (@({}) -cnotcontains $Mode)", words.join(", "))),
        "mode check"
    );
    for (mode, word) in Mode::ALL.iter().zip(WINDOWS_MODES) {
        assert_eq!(mode.word(), word);
    }
    // Programs only by absolute path from fixed folders.
    for line in [
        "$Msiexec = Join-Path -Path ([Environment]::SystemDirectory) -ChildPath 'msiexec.exe'",
        "$RayExe = Join-Path -Path ([Environment]::GetFolderPath('ProgramFiles')) -ChildPath 'Rayfish\\ray.exe'",
        "$SetupParent = Join-Path -Path ([Environment]::GetFolderPath('CommonApplicationData')) -ChildPath 'Nestwork'",
    ] {
        assert!(s.lines().any(|l| l == line), "{line}");
    }
    // Nothing comes from the environment (a user variable can shadow a system
    // one); the only `$env:` lines are the two that close it.
    let env_lines: Vec<&str> = s
        .lines()
        .filter(|l| l.to_ascii_lowercase().contains("$env:"))
        .collect();
    assert_eq!(env_lines, WINDOWS_LOCKDOWN);
}

/// The two lines that keep the calling account's modules and programs out
/// of the elevated process (a module or a `Join-Path.ps1` the user can write
/// would otherwise run as administrator).
const WINDOWS_LOCKDOWN: [&str; 2] = [
    "$env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')",
    "$env:Path = [Environment]::SystemDirectory + ';' + $PSHOME",
];

/// They come first: right after `param`, before anything that could look up
/// a command (scripts/install-test.ps1 runs the script with a hostile module
/// folder and PATH to prove it).
#[test]
fn windows_script_closes_module_path_and_path_first() {
    let code: Vec<&str> = WINDOWS_SCRIPT
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .collect();
    assert_eq!(
        code[0],
        "param([string]$Sid, [string]$Mode, [scriptblock]$Rule)"
    );
    assert_eq!(code[1..3], WINDOWS_LOCKDOWN);
}

/// Dropping comment lines, blank lines and indentation changes no code: the
/// script has no here-string (whose lines would be text) and no block
/// comment, and the compact form keeps every code line in order.
#[test]
fn windows_compact_drops_only_comments_blanks_and_indentation() {
    let s = WINDOWS_SCRIPT;
    for line in s.lines() {
        let t = line.trim_end();
        assert!(
            !t.ends_with("@'") && !t.ends_with("@\""),
            "here-string: {line}"
        );
        assert!(
            !line.contains("<#") && !line.contains("#>"),
            "block comment: {line}"
        );
    }
    let compact = windows_compact(s);
    let code: Vec<&str> = s
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .collect();
    assert_eq!(compact.lines().count(), code.len());
    for (c, l) in compact.lines().zip(&code) {
        assert_eq!(c, l.trim_start());
    }
    assert!(compact.starts_with("param([string]$Sid, [string]$Mode, [scriptblock]$Rule)\n"));
    assert!(compact.ends_with("exit 0"));
    assert_eq!(windows_compact("  # c\n\n  a  \n\tb\n# d\n"), "a  \nb");
}

/// The UAC launch fits Windows' 32 767-character command line with room to
/// spare, for the longest SID the script accepts.
#[test]
fn windows_encoded_command_fits_the_command_line_limit() {
    let sid = "S-1-5-21-4294967295-4294967295-4294967295-4294967295";
    let script = windows_compact(WINDOWS_SCRIPT);
    // L5's firewall rule goes in as the third argument.
    let rule = WINDOWS_RULE_SCRIPT.trim_end_matches('\n');
    let text = format!("& {{\n{script}\n}} '{sid}' 'install' {{\n{rule}\n}}");
    let utf16_bytes = text.encode_utf16().count() * 2;
    let base64 = utf16_bytes.div_ceil(3) * 4;
    let exe = r"C:\WINDOWS\Sysnative\WindowsPowerShell\v1.0\powershell.exe";
    let line =
        format!("\"{exe}\" -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ")
            .len()
            + base64;
    assert!(line < 28_000, "command line {line} characters");
}

/// The rule scripts as `scripts/release-test.sh` and `scripts/install-test.ps1`
/// read them from host_fw.rs (they run without cargo): the lines between
/// `pub const NAME: &str = "\` and `";`. That reading gives the constants
/// exactly, and they fit where install.ps1 puts them (a single-quoted
/// here-string; the add script as one block argument).
#[test]
fn windows_rule_scripts_read_from_source_equal_the_constants() {
    let source = include_str!("../../../nest-core/src/services/host_fw.rs");
    let read = |name: &str| {
        let start = format!("pub const {name}: &str = \"\\");
        source
            .lines()
            .skip_while(|l| *l != start)
            .skip(1)
            .take_while(|l| *l != "\";")
            .map(|l| format!("{l}\n"))
            .collect::<String>()
    };
    assert_eq!(read("WINDOWS_RULE_SCRIPT"), WINDOWS_RULE_SCRIPT);
    assert_eq!(read("WINDOWS_RULE_REMOVE"), WINDOWS_RULE_REMOVE);
    for text in [WINDOWS_RULE_SCRIPT, WINDOWS_RULE_REMOVE] {
        assert!(text.is_ascii() && !text.contains(['\\', '"']), "{text}");
        assert!(!text.lines().any(|l| l.starts_with("'@")), "{text}");
    }
    assert!(WINDOWS_RULE_SCRIPT.starts_with("& {\n") && WINDOWS_RULE_SCRIPT.ends_with("\n}\n"));
    assert_eq!(WINDOWS_RULE_REMOVE.lines().count(), 1);
}

/// Production header, test assignments, production body.
fn script_with(overrides: &str) -> String {
    format!("{}{overrides}{SCRIPT_BODY}", script_header())
}

// ---------------------------------------------------------------------------
// The root script under /bin/sh, with fake tools (Unix only)

#[cfg(unix)]
mod root_script;
