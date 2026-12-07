//! The root script under `/bin/sh`, with fake tools. Unix only: it needs
//! `/bin/sh`, Unix modes and uids (the script itself is macOS-only).

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::*;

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
