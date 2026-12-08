//! Black-box tests of the `nestwork` binary.
//!
//! Everything here must stay true after every slice implements its command,
//! so no slice needs to edit this file. Per-command behaviour is tested in the
//! slice's own test file.

#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_testkit::homes::TempHome;

/// Every v1 subcommand (docs/headless-core-plan.md §5, binary name per §11).
const COMMANDS: &[&str] = &[
    "status",
    "peers",
    "ping",
    "invite",
    "join",
    "requests",
    "ssh-access",
    "ls",
    "cat",
    "shell",
    "exec",
    "trust-reset",
    "clip",
    "services",
    "share",
    "unshare",
    "forward",
    "daemon",
    "engine",
    "pending",
    "approve",
    "deny",
    "revoke",
    "machines",
];

/// Exit codes documented in AGENTS.md.
const DOCUMENTED_EXIT_CODES: &[i32] = &[0, 1, 2, 3];

/// `nestwork` with a clean env: HOME and NEST_HOME point into `home`, the
/// Rayfish socket override points at `ray_socket`, stdin is empty.
fn nestwork(home: &TempHome, ray_socket: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env("HOME", home.root().join("user home"))
        .env(NEST_HOME_ENV, home.paths().home())
        .env(NEST_RAY_SOCKET_ENV, ray_socket)
        .stdin(Stdio::null());
    cmd
}

fn run(mut cmd: Command) -> Output {
    cmd.output().expect("run nestwork")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn help_lists_every_planned_command() {
    let home = TempHome::new().unwrap();
    let out = run(nestwork(&home, &home.root().join("ray.sock"), &["--help"]));
    assert!(out.status.success(), "{}", stderr(&out));
    let help = stdout(&out);
    assert!(help.contains("Usage: nestwork"), "{help}");
    for cmd in COMMANDS {
        assert!(
            help.lines()
                .any(|l| l.trim_start().starts_with(&format!("{cmd} "))),
            "`{cmd}` missing from --help:\n{help}"
        );
    }
}

#[test]
fn version_prints_crate_version() {
    let home = TempHome::new().unwrap();
    let out = run(nestwork(
        &home,
        &home.root().join("ray.sock"),
        &["--version"],
    ));
    assert!(out.status.success());
    assert_eq!(
        stdout(&out).trim(),
        format!("nestwork {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn no_subcommand_is_a_usage_error() {
    let home = TempHome::new().unwrap();
    let out = run(nestwork(&home, &home.root().join("ray.sock"), &[]));
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("Usage: nestwork"));
}

/// Help and version never touch disk or the Rayfish socket: `--help`,
/// `--version` and `<cmd> --help` for every command each exit 0, create no
/// file anywhere under the temp root, and never connect to the socket.
/// Windows: the socket is a fake Rayfish pipe that counts connections.
#[test]
fn help_and_version_write_no_files_and_make_no_connections() {
    let home = TempHome::new().unwrap();
    #[cfg(unix)]
    let ray_socket = home.root().join("ray.sock");
    #[cfg(unix)]
    let listener = UnixListener::bind(&ray_socket).unwrap();
    #[cfg(unix)]
    listener.set_nonblocking(true).unwrap();
    #[cfg(windows)]
    let ray = nest_testkit::fake_ray::FakeRay::start();
    #[cfg(windows)]
    let ray_socket = ray.socket().to_owned();
    let before = tree(home.root());

    let mut runs: Vec<Vec<&str>> = vec![vec!["--help"], vec!["--version"], vec!["help"]];
    runs.extend(COMMANDS.iter().map(|c| vec![*c, "--help"]));
    for args in &runs {
        let out = run(nestwork(&home, &ray_socket, args));
        assert_eq!(
            out.status.code(),
            Some(0),
            "`nestwork {}` failed: {}",
            args.join(" "),
            stderr(&out)
        );
        assert!(!stdout(&out).is_empty(), "`nestwork {}`", args.join(" "));
    }

    // NEST_HOME unset: the default home under HOME must not appear either.
    let mut cmd = nestwork(&home, &ray_socket, &["--help"]);
    cmd.env_remove(NEST_HOME_ENV);
    assert_eq!(run(cmd).status.code(), Some(0));

    assert_eq!(
        tree(home.root()),
        before,
        "files appeared under the temp root"
    );
    #[cfg(unix)]
    match listener.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("nestwork connected to the Rayfish socket: {other:?}"),
    }
    #[cfg(windows)]
    assert_eq!(
        ray.connections(),
        0,
        "nestwork connected to the Rayfish pipe"
    );
}

/// Windows (X-W2): with no Rayfish pipe, `status` says Rayfish is not
/// running and exits 3, without creating anything.
#[cfg(windows)]
#[test]
fn status_without_rayfish_exits_3() {
    let home = TempHome::new().unwrap();
    let ray_socket = home.root().join("ray.sock");
    let before = tree(home.root());
    let out = run(nestwork(&home, &ray_socket, &["status"]));
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(3), "{err}");
    assert!(err.contains("Rayfish is not running"), "{err}");
    assert_eq!(
        tree(home.root()),
        before,
        "files appeared under the temp root"
    );
}

/// Windows (X-W0): what needs the engine says it is not there yet and
/// exits 2, without creating anything.
#[cfg(windows)]
#[test]
fn daemon_is_not_yet_on_windows() {
    let home = TempHome::new().unwrap();
    let ray_socket = home.root().join("ray.sock");
    let before = tree(home.root());
    for (args, what) in [
        (&["daemon"][..], "the Nestwork engine"),
        (&["machines"][..], "the Nestwork engine"),
    ] {
        let out = run(nestwork(&home, &ray_socket, args));
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("not yet on Windows"), "{args:?}: {err}");
        assert!(err.contains(what), "{args:?}: {err}");
    }
    assert_eq!(
        tree(home.root()),
        before,
        "files appeared under the temp root"
    );
}

/// Every command, run bare with an empty home and no Rayfish daemon, ends with
/// a documented exit code and never panics. Long-running commands (`daemon`)
/// are stopped after a grace period; still running counts as a pass.
#[test]
fn no_command_panics_with_empty_home_and_no_daemon() {
    const GRACE: Duration = Duration::from_secs(5);

    let started: Vec<(&str, TempHome, Child)> = COMMANDS
        .iter()
        .map(|name| {
            let home = TempHome::new().unwrap();
            let ray_socket = home.root().join("no-daemon.sock");
            let child = nestwork(&home, &ray_socket, &[name])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn nestwork");
            (*name, home, child)
        })
        .collect();

    let deadline = Instant::now() + GRACE;
    for (name, _home, mut child) in started {
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let still_running = child.try_wait().unwrap().is_none();
        if still_running {
            child.kill().unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let err = stderr(&out);
        assert!(!err.contains("panicked"), "`{name}` panicked: {err}");
        if !still_running {
            let code = out.status.code();
            assert!(
                code.is_some_and(|c| DOCUMENTED_EXIT_CODES.contains(&c)),
                "`{name}` exited with {:?} (want one of {DOCUMENTED_EXIT_CODES:?}): {err}",
                out.status
            );
        }
    }
}

/// Every path under `dir`, recursively, sorted.
fn tree(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() && !path.is_symlink() {
                stack.push(path.clone());
            }
            out.push(path);
        }
    }
    out.sort();
    out
}
