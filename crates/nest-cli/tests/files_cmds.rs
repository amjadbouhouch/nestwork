//! `nestwork ls` and `nestwork cat` as a real binary: the fake Rayfish daemon
//! answers `Status` and `FirewallSshShow`, the testkit SSH server on `::1`
//! runs the system `sftp-server` over a temp tree. Slice S4.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::fs;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayMessage, RayPeerState, RayRole, Reply, endpoint_hex, network,
    peer, stale_socket,
};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{TestSshServer, sftp_server_path};

const USER: &str = "alice";

/// Missing `sftp-server` fails the test (it must not pass silently).
macro_rules! need_sftp_server {
    () => {
        assert!(
            sftp_server_path().is_some(),
            "OpenSSH sftp-server not found: install it (Debian/Ubuntu: \
             `apt-get install openssh-sftp-server`; macOS ships /usr/libexec/sftp-server)"
        );
    };
}

/// Rayfish `FirewallSshState` (rf:src/daemon/mesh/firewall.rs:885-889) with this port.
fn ssh_state(port: u16) -> Reply {
    Reply::with(move || RayMessage::FirewallSshState {
        enabled: true,
        port,
        networks: Vec::new(),
    })
}

/// Self = seed 1; "desktop" (seed 2) at `ip` on network "home".
fn roster(ip: Ipv6Addr) -> FakeStatus {
    let mut desktop = peer(2, Some("desktop"), RayPeerState::Active);
    desktop.ipv6 = ip;
    FakeStatus::new(1).network(network("home", RayRole::Member, vec![desktop]))
}

fn daemon(status: FakeStatus, ssh_port: u16) -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(status));
    ray.on(Kind::of(&RayMessage::FirewallSshShow), ssh_state(ssh_port));
    ray
}

struct Env {
    _tree: TempHome,
    home_dir: PathBuf,
    nest: TempHome,
    srv: TestSshServer,
    ray: FakeRay,
}

async fn env() -> Env {
    // TempHome's root is a fresh temp dir (with a space in its name): the tree goes there.
    let tree = TempHome::new().unwrap();
    let home_dir = fs::canonicalize(tree.root()).unwrap().join("home");
    fs::create_dir(&home_dir).unwrap();
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(&home_dir)
        .start()
        .await
        .unwrap();
    let ray = daemon(roster(Ipv6Addr::LOCALHOST), srv.port());
    Env {
        _tree: tree,
        home_dir,
        nest: TempHome::new().unwrap(),
        srv,
        ray,
    }
}

async fn nestwork_at(socket: &Path, nest: &TempHome, args: &[&str]) -> Output {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_nestwork"))
        .args(args)
        .env("HOME", nest.root())
        .env(NEST_HOME_ENV, nest.paths().home())
        .env(NEST_RAY_SOCKET_ENV, socket)
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run nestwork")
}

impl Env {
    async fn run(&self, args: &[&str]) -> Output {
        let mut all = args.to_vec();
        all.extend(["--user", USER]);
        nestwork_at(self.ray.socket(), &self.nest, &all).await
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.home_dir.join(rel)
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[tokio::test]
async fn ls_escapes_hostile_names_in_text() {
    need_sftp_server!();
    let e = env().await;
    let d = e.path("Projects");
    fs::create_dir(&d).unwrap();
    fs::create_dir(d.join("src")).unwrap();
    for n in [
        "new\nline.txt",
        "\x1b[2J\x1b]0;pwn\x07",
        "\u{202E}gnp.exe",
        "with space",
        "日本語",
    ] {
        fs::write(d.join(n), b"abc").unwrap();
    }
    let out = e.run(&["ls", "desktop:~/Projects"]).await;
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    eprintln!("sample ls output:\n{stdout}");
    assert_eq!(stdout.lines().count(), 6, "{stdout}");
    assert!(
        !stdout.contains('\x1b') && !stdout.contains('\x07'),
        "{stdout:?}"
    );
    assert!(!stdout.contains('\u{202E}'), "{stdout:?}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines[0].starts_with('d') && lines[0].ends_with("  src/"),
        "{stdout}"
    );
    for want in [
        "  new\\nline.txt",
        "  \\x1b[2J\\x1b]0;pwn\\x07",
        "  \\u{202e}gnp.exe",
        "  with space",
        "  日本語",
    ] {
        assert!(
            lines.iter().any(|l| l.ends_with(want)),
            "{want:?} in\n{stdout}"
        );
    }
    // The port came from Rayfish, the address from Status.
    let kinds = e.ray.request_kinds();
    assert!(kinds.iter().any(|k| k == "FirewallSshShow"), "{kinds:?}");
    assert_eq!(e.srv.recorded().subsystems, ["sftp"]);
    // First connection pins the host key and says so.
    assert!(
        text(&out.stderr).contains("new host key"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test]
async fn ls_json_is_exact_and_escaped() {
    need_sftp_server!();
    let e = env().await;
    fs::create_dir(e.path("j")).unwrap();
    fs::write(e.path("j/a\n\x1b\u{202E}é"), b"12345").unwrap();
    let out = e.run(&["ls", "--json", "desktop:j"]).await;
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(stdout.is_ascii(), "{stdout}");
    assert!(
        stdout.contains(concat!(
            r#"      "name": "a\n\u001b\u202e\u00e9","#,
            "\n",
            r#"      "name_lossy": false,"#,
            "\n",
            r#"      "kind": "file","#,
            "\n",
            r#"      "size": 5,"#,
        )),
        "{stdout}"
    );
    assert!(stdout.contains("\"truncated\": false"), "{stdout}");
}

#[tokio::test]
async fn ls_empty_dir_prints_nothing() {
    need_sftp_server!();
    let e = env().await;
    fs::create_dir(e.path("empty")).unwrap();
    let out = e.run(&["ls", "desktop:empty"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty());
}

#[tokio::test]
async fn ls_cap_says_truncated() {
    need_sftp_server!();
    let e = env().await;
    fs::create_dir(e.path("many")).unwrap();
    for i in 0..12 {
        fs::write(e.path(&format!("many/f{i:02}")), b"").unwrap();
    }
    let out = e.run(&["ls", "--max-entries", "10", "desktop:many"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).lines().count(), 10);
    assert!(
        text(&out.stderr).contains("first 10 entries"),
        "{}",
        text(&out.stderr)
    );
    let json = e
        .run(&["ls", "--json", "--max-entries", "10", "desktop:many"])
        .await;
    assert!(text(&json.stdout).contains("\"truncated\": true"));
}

#[tokio::test]
async fn cat_prints_text_and_binary_raw_to_a_pipe() {
    need_sftp_server!();
    let e = env().await;
    fs::write(e.path("notes.md"), b"# notes\nline 2\n").unwrap();
    let bin = b"\x7fELF\0\0\x01\x02\xff";
    fs::write(e.path("prog"), bin).unwrap();
    let out = e.run(&["cat", "desktop:notes.md"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(out.stdout, b"# notes\nline 2\n");
    // stdout is a pipe here: binary goes through unchanged (a terminal is
    // refused unless --binary; see cmd::cat::decide unit test).
    let out = e.run(&["cat", "desktop:prog"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(out.stdout, bin);
}

#[tokio::test]
async fn cat_over_max_writes_max_bytes_and_exits_1() {
    need_sftp_server!();
    let e = env().await;
    fs::write(e.path("ten"), b"0123456789").unwrap();
    let exact = e.run(&["cat", "--max", "10", "desktop:ten"]).await;
    assert_eq!(exact.status.code(), Some(0), "{}", text(&exact.stderr));
    assert_eq!(exact.stdout, b"0123456789");
    let cut = e.run(&["cat", "--max", "9", "desktop:ten"]).await;
    assert_eq!(cut.status.code(), Some(1));
    assert_eq!(cut.stdout, b"012345678");
    let err = text(&cut.stderr);
    assert!(err.contains("truncated") && err.contains("--max"), "{err}");
}

#[tokio::test]
async fn cat_missing_file_is_not_found() {
    need_sftp_server!();
    let e = env().await;
    let out = e.run(&["cat", "desktop:nope\x1b[2J"]).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = text(&out.stderr);
    assert!(
        err.contains("not found:") && err.contains("nope\\x1b[2J"),
        "{err:?}"
    );
    assert!(!err.contains('\x1b'));
}

#[tokio::test]
async fn unknown_peer_is_s1_error() {
    let nest = TempHome::new().unwrap();
    let ray = daemon(roster(Ipv6Addr::LOCALHOST), 22);
    let out = nestwork_at(ray.socket(), &nest, &["ls", "laptop2:~"]).await;
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("no machine named \"laptop2\""), "{err}");
}

#[tokio::test]
async fn ambiguous_peer_is_s1_error() {
    let nest = TempHome::new().unwrap();
    let mut other = peer(3, Some("desktop"), RayPeerState::Active);
    other.ipv6 = Ipv6Addr::LOCALHOST;
    let status = roster(Ipv6Addr::LOCALHOST).network(network("work", RayRole::Member, vec![other]));
    let ray = daemon(status, 22);
    let out = nestwork_at(ray.socket(), &nest, &["cat", "desktop:x"]).await;
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("matches several machines"), "{err}");
}

#[tokio::test]
async fn peer_offline_is_s3_error() {
    // A port nothing listens on: connection refused at once.
    let port = {
        let l = std::net::TcpListener::bind("[::1]:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let nest = TempHome::new().unwrap();
    let ray = daemon(roster(Ipv6Addr::LOCALHOST), port);
    let out = nestwork_at(ray.socket(), &nest, &["ls", "desktop:", "--user", USER]).await;
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("offline or unreachable"), "{err}");
    assert!(err.contains(&format!("mesh SSH port {port}")), "{err}");
    assert!(err.contains("[ssh.ports] in config.toml"), "{err}");
}

#[tokio::test]
async fn rayfish_down_exits_3() {
    let nest = TempHome::new().unwrap();
    let sock = stale_socket(nest.root());
    let out = nestwork_at(&sock, &nest, &["cat", "desktop:x"]).await;
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
}

#[tokio::test]
async fn target_without_peer_is_an_error() {
    let nest = TempHome::new().unwrap();
    let sock = stale_socket(nest.root());
    // Usage error (exit 2), before Rayfish or the network is touched.
    for bad in ["notes.md", ":x", "[fd00::1]x"] {
        let out = nestwork_at(&sock, &nest, &["ls", bad]).await;
        assert_eq!(out.status.code(), Some(2), "{bad}: {}", text(&out.stderr));
        assert!(text(&out.stderr).contains("<peer>:<path>"), "{bad}");
    }
    let out = nestwork_at(&sock, &nest, &["cat", "notes.md"]).await;
    assert_eq!(out.status.code(), Some(2));
}

#[tokio::test]
async fn ssh_ports_override_wins_over_local_port() {
    need_sftp_server!();
    let e = env().await;
    fs::write(e.path("hi.txt"), b"hi").unwrap();
    // Rayfish reports a local port nothing listens on; config.toml points
    // this peer at the test server.
    let closed = {
        let l = std::net::TcpListener::bind("[::1]:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let ray = daemon(roster(Ipv6Addr::LOCALHOST), closed);
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(e.nest.paths().home())
            .unwrap();
    }
    for key in ["desktop".to_owned(), format!("\"{}\"", endpoint_hex(2))] {
        fs::write(
            e.nest.paths().config_file(),
            format!("[ssh.ports]\n{key} = {}\n", e.srv.port()),
        )
        .unwrap();
        let out = nestwork_at(
            ray.socket(),
            &e.nest,
            &["cat", "desktop:hi.txt", "--user", USER],
        )
        .await;
        assert_eq!(out.status.code(), Some(0), "{key}: {}", text(&out.stderr));
        assert_eq!(out.stdout, b"hi");
    }
    // The override is used without asking Rayfish for the local port.
    let kinds = ray.request_kinds();
    assert!(!kinds.iter().any(|k| k == "FirewallSshShow"), "{kinds:?}");
    // Without the override the local (closed) port is used: offline.
    fs::write(e.nest.paths().config_file(), "").unwrap();
    let out = nestwork_at(
        ray.socket(),
        &e.nest,
        &["cat", "desktop:hi.txt", "--user", USER],
    )
    .await;
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains(&format!("mesh SSH port {closed}")));
}
