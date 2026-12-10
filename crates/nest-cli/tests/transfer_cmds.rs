//! `nestwork send` and `nestwork files` run as a real binary against the
//! strict fake Rayfish daemon (Unix socket or Windows pipe). Slice F-1.
//!
//! Golden files live in `tests/golden/`. Regenerate after a deliberate output
//! change: `UPDATE_GOLDEN=1 cargo test -p nest-cli --test transfer_cmds`,
//! then review the diff.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::client::OPERATOR_FIX;
use nest_core::ray::mutate::{TRUST_USER_SOCKET_ENV, TRUST_USER_SOCKET_WARNING};
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, Reply, endpoint_hex, network, peer, stale_socket,
};
use nest_testkit::fake_ray::{RayPeerState as PeerState, RayRole as NetworkRole};
use nest_testkit::homes::TempHome;

/// A home for one run: Nestwork's home and the user's home (HOME, and
/// USERPROFILE for Windows), whose `Downloads` accepted files go to.
struct Env {
    home: TempHome,
}

impl Env {
    fn new() -> Self {
        let home = TempHome::new().unwrap();
        std::fs::create_dir_all(home.root().join("user")).unwrap();
        Self { home }
    }

    fn user(&self) -> PathBuf {
        self.home.root().join("user")
    }

    fn run(&self, socket: &Path, args: &[&str]) -> Output {
        self.run_with_home(socket, self.home.paths().home(), args)
    }

    /// The Nestwork home inside the user's home (Windows keeps written
    /// Nestwork state only inside the profile).
    fn profile_home(&self) -> nest_core::Paths {
        nest_core::Paths::at(self.user().join(".nestwork")).unwrap()
    }

    /// [`Env::run`] with the Nestwork home in the user's home.
    fn run_in_profile(&self, socket: &Path, args: &[&str]) -> Output {
        self.run_with_home(socket, self.profile_home().home(), args)
    }

    fn run_with_home(&self, socket: &Path, nest_home: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_nestwork"))
            .args(args)
            .current_dir(self.user())
            .env("HOME", self.user())
            .env("USERPROFILE", self.user())
            .env(NEST_HOME_ENV, nest_home)
            .env(NEST_RAY_SOCKET_ENV, socket)
            .env(TRUST_USER_SOCKET_ENV, "1")
            .stdin(Stdio::null())
            .output()
            .expect("run nestwork")
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr)
        .lines()
        .filter(|l| *l != TRUST_USER_SOCKET_WARNING)
        .map(|l| format!("{l}\n"))
        .collect()
}

fn assert_golden(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_GOLDEN=1)", path.display()));
    assert_eq!(actual, want, "output differs from {}", path.display());
}

/// Self = seed 1; "desktop" (2) connected, "laptop" (3) idle, on "home".
fn roster() -> FakeStatus {
    FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Member,
        vec![
            peer(2, Some("desktop"), PeerState::Active),
            peer(3, Some("laptop"), PeerState::Idle),
        ],
    ))
}

fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster()));
    ray
}

#[test]
fn send_offers_or_queues_each_file() {
    let ray = fake();
    let env = Env::new();
    std::fs::write(env.user().join("a.txt"), b"hello").unwrap();
    std::fs::write(env.user().join("b.bin"), vec![0u8; 2048]).unwrap();
    let out = env.run(ray.socket(), &["send", "laptop", "a.txt", "b.bin"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let to_desktop = env.run(ray.socket(), &["send", "desktop.home.ray", "a.txt"]);
    assert_eq!(to_desktop.status.code(), Some(0), "{}", stderr(&to_desktop));
    assert_golden(
        "send.txt",
        &format!("{}{}", stdout(&out), stdout(&to_desktop)),
    );
    let sent = ray.files_sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].peer, endpoint_hex(3));
    assert_eq!(sent[0].data, b"hello");
    assert_eq!(sent[2].peer, endpoint_hex(2));
}

#[test]
fn a_bad_file_does_not_stop_the_others() {
    let ray = fake();
    let env = Env::new();
    std::fs::write(env.user().join("a.txt"), b"hello").unwrap();
    std::fs::create_dir(env.user().join("folder")).unwrap();
    let out = env.run(
        ray.socket(),
        &["send", "desktop", "missing.txt", "folder", "a.txt"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).starts_with("Offered a.txt"),
        "{}",
        stdout(&out)
    );
    let err = stderr(&out);
    assert!(err.contains("missing.txt"), "{err}");
    assert!(err.contains("folder is not a regular file"), "{err}");
    assert!(err.contains("2 of 3 files were not sent"), "{err}");
    assert_eq!(ray.files_sent().len(), 1);
}

#[test]
fn send_refusals_and_exit_codes() {
    let env = Env::new();
    std::fs::write(env.user().join("a.txt"), b"x").unwrap();
    let ray = fake();
    let out = env.run(ray.socket(), &["send", "nobody", "a.txt"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("no machine named \"nobody\""),
        "{}",
        stderr(&out)
    );

    ray.set_auth(Auth::NotOperator);
    let out = env.run(ray.socket(), &["send", "desktop", "a.txt", "a.txt"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains(OPERATOR_FIX), "{}", stderr(&out));
    assert_eq!(
        stderr(&out).matches("permission denied").count(),
        1,
        "stops at the first refusal: {}",
        stderr(&out)
    );
    assert!(ray.files_sent().is_empty());

    let out = env.run(
        &stale_socket(env.home.root()),
        &["send", "desktop", "a.txt"],
    );
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));

    let out = env.run(ray.socket(), &["send", "desktop"]);
    assert_eq!(out.status.code(), Some(2), "a file is required");
}

#[test]
fn files_lists_waiting_queued_and_transfers() {
    let ray = fake();
    let env = Env::new();
    let empty = env.run(ray.socket(), &["files"]);
    assert_eq!(empty.status.code(), Some(0), "{}", stderr(&empty));
    assert_eq!(
        stdout(&empty),
        "No files waiting, queued or moving.\n\
         Require approval: off. The Nestwork engine is not running, so files wait until you \
         accept them.\n"
    );

    ray.add_incoming_file(2, "holiday\u{1b}[31m.jpg", 3 * 1024 * 1024);
    ray.add_incoming_file(7, "from-a-stranger.txt", 12);
    std::fs::write(env.user().join("notes.txt"), b"queued bytes").unwrap();
    std::fs::write(env.user().join("live.txt"), b"live").unwrap();
    assert!(
        env.run(ray.socket(), &["send", "laptop", "notes.txt"])
            .status
            .success()
    );
    assert!(
        env.run(ray.socket(), &["send", "desktop", "live.txt"])
            .status
            .success()
    );
    let out = env.run(ray.socket(), &["files"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("files-list.txt", &stdout(&out));
}

#[test]
fn accept_saves_into_downloads_and_reject_drops() {
    let ray = fake();
    ray.set_accept_writes(true);
    let env = Env::new();
    let id = ray.add_incoming_file(2, "report.pdf", 5);
    let out = env.run(ray.socket(), &["files", "accept", &id.to_string()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let downloads = env.user().join("Downloads");
    let want = downloads.join("report.pdf");
    assert_eq!(
        stdout(&out),
        format!("Saved file {id} to {}\n", want.display())
    );
    assert_eq!(
        ray.file_accepts()[0].output.as_deref(),
        Some(downloads.to_str().unwrap())
    );

    // Review F-2 r1 #8: a file that could not be marked says so (here
    // Rayfish wrote nothing where it said).
    ray.set_accept_writes(false);
    let id = ray.add_incoming_file(2, "x.txt", 1);
    let out = env.run(
        ray.socket(),
        &["files", "accept", &id.to_string(), "--into", "inbox"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).ends_with(
            "\nNot marked as downloaded: open it only if you trust the device that sent it.\n"
        ),
        "{}",
        stdout(&out)
    );
    // A relative --into is made absolute here, not by the daemon (from the
    // current folder, which macOS reports through /private/var).
    let into = PathBuf::from(ray.file_accepts()[1].output.clone().unwrap());
    assert!(into.is_absolute(), "{}", into.display());
    assert_eq!(into.file_name().and_then(|n| n.to_str()), Some("inbox"));
    assert_eq!(
        std::fs::canonicalize(into.parent().unwrap()).unwrap(),
        std::fs::canonicalize(env.user()).unwrap()
    );

    let id = ray.add_incoming_file(2, "spam.txt", 1);
    let out = env.run(ray.socket(), &["files", "reject", &id.to_string()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).starts_with(&format!("Rejected file {id}.")),
        "{}",
        stdout(&out)
    );
    assert!(ray.incoming_files().is_empty());

    for verb in ["accept", "reject"] {
        let out = env.run(ray.socket(), &["files", verb, "99"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            stderr(&out).contains("no file with id 99 is waiting for you"),
            "{}",
            stderr(&out)
        );
    }
    let out = env.run(ray.socket(), &["files", "accept", "abc"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn help_touches_nothing() {
    let ray = fake();
    let env = Env::new();
    for args in [
        &["send", "--help"][..],
        &["files", "--help"],
        &["files", "accept", "--help"],
        &["files", "approval", "--help"],
    ] {
        let out = env.run(ray.socket(), args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
    }
    assert_eq!(ray.connections(), 0);
}

/// F-2: `files approval on|off` with no engine running saves the setting
/// (private file) for the next start, and `files` shows it.
#[test]
fn approval_is_saved_without_an_engine_and_shown() {
    let ray = fake();
    let env = Env::new();
    let out = env.run_in_profile(ray.socket(), &["files", "approval", "on"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "Require approval is on: files sent to this machine wait until you accept them \
         (`nestwork files`).\n\
         (Saved; the Nestwork engine is not running, it applies when it starts.)\n"
    );
    let settings = std::fs::read_to_string(env.profile_home().files_settings()).unwrap();
    assert!(settings.contains("require_approval = true"), "{settings}");
    let out = env.run_in_profile(ray.socket(), &["files"]);
    assert!(
        stdout(&out).ends_with(
            "Require approval: on. The Nestwork engine is not running, so files wait until you \
             accept them.\n"
        ),
        "{}",
        stdout(&out)
    );
    let out = env.run_in_profile(ray.socket(), &["files", "approval", "off"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("Require approval is off"));
    let out = env.run_in_profile(ray.socket(), &["files", "approval", "maybe"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        ray.connections(),
        2,
        "only the two `files` listings reached Rayfish"
    );
}

/// F-2: a corrupt settings file is reported, approval reads off.
#[test]
fn a_corrupt_settings_file_is_reported() {
    let ray = fake();
    let env = Env::new();
    assert!(
        env.run_in_profile(ray.socket(), &["files", "approval", "off"])
            .status
            .success()
    );
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(env.profile_home().files_settings())
            .unwrap();
        f.write_all(b"\n[[[").unwrap();
    }
    let out = env.run_in_profile(ray.socket(), &["files"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Require approval: off."), "{text}");
    assert!(text.contains("Settings: "), "{text}");
    assert!(text.contains("approval off"), "{text}");
}
