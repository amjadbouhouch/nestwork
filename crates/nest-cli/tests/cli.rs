//! Black-box tests of the `nestwork` binary.

use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output};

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

/// Run `nestwork` with a clean env: HOME and NEST_HOME point into `home`,
/// the Rayfish socket override points at `ray_socket`.
fn nestwork(home: &TempHome, ray_socket: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(args)
        .env("HOME", home.root().join("user home"))
        .env("NEST_HOME", home.paths().home())
        .env("NEST_RAY_SOCKET", ray_socket)
        .output()
        .expect("run nestwork")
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
    let out = nestwork(&home, &home.root().join("ray.sock"), &["--help"]);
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
    let out = nestwork(&home, &home.root().join("ray.sock"), &["--version"]);
    assert!(out.status.success());
    assert_eq!(
        stdout(&out).trim(),
        format!("nestwork {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unimplemented_command_exits_2_with_message() {
    let home = TempHome::new().unwrap();
    for cmd in COMMANDS {
        let out = nestwork(&home, &home.root().join("ray.sock"), &[cmd]);
        assert_eq!(out.status.code(), Some(2), "`{cmd}`: {}", stderr(&out));
        let err = stderr(&out);
        assert!(
            err.contains(&format!("`nestwork {cmd}` is not yet implemented")),
            "`{cmd}` stderr: {err}"
        );
        assert!(stdout(&out).is_empty(), "`{cmd}` wrote to stdout");
    }
}

#[test]
fn no_subcommand_is_a_usage_error() {
    let home = TempHome::new().unwrap();
    let out = nestwork(&home, &home.root().join("ray.sock"), &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("Usage: nestwork"));
}

/// `--help`, `--version` and a command run must not create files in the
/// Nestwork home or the user home, and must not connect to the Rayfish socket.
#[test]
fn startup_writes_no_files_and_makes_no_connections() {
    let home = TempHome::new().unwrap();
    let ray_socket = home.root().join("ray.sock");
    let listener = UnixListener::bind(&ray_socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let before = list(home.root());
    for args in [&["--help"][..], &["--version"], &["status"], &["peers"]] {
        nestwork(&home, &ray_socket, args);
    }
    assert_eq!(
        list(home.root()),
        before,
        "files appeared under the temp root"
    );
    assert!(!home.paths().home().exists());
    assert!(!home.root().join("user home").exists());

    match listener.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("nestwork connected to the Rayfish socket: {other:?}"),
    }

    // Same with NEST_HOME unset: the default home must not be created either.
    let out = Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .arg("--help")
        .env("HOME", home.root().join("user home"))
        .env_remove("NEST_HOME")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(list(home.root()), before);
}

fn list(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
