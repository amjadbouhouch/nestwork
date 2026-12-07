//! End to end (slice S10): the real `nestwork` binary as a user of machine
//! "a" against two running engines, as on two real machines.
//!
//! Each machine is a [`MeshNode`]: a real engine in its own temp home, its
//! own fake Rayfish (strict, `rf:` lines cited in fake_ray.rs) whose `Status`
//! lists the other machine at `::1`, and its own testkit SSH server (mesh
//! SSH stand-in: exec, real `sftp-server`, `direct-tcpip`,
//! `direct-streamlocal`). a's `config.toml` names b's mesh SSH port and login
//! user (`[ssh.ports]`, `[ssh.users]`), so the CLI never asks Rayfish for a
//! port. One test, in order: status → peers → ls → cat → exec → approvals +
//! clip push → services <peer> → forward. Each step checks real output.
//!
//! No Rayfish, no second machine, no sudo, no network beyond `::1` and
//! `127.0.0.1`, no real clipboard (`MemoryClipboard`s).

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::net::Ipv4Addr;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nest_core::clip::MemoryClipboard;
use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_testkit::fake_ray::{endpoint_hex, short_hex};
use nest_testkit::ssh_server::sftp_server_path;
use nest_testkit::two_engines::{MESH_USER, MeshNode, MeshSpec, mesh_pair};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const A: MeshSpec = MeshSpec { seed: 1, name: "a" };
const B: MeshSpec = MeshSpec { seed: 2, name: "b" };
/// Budget of the whole run (plan §5 S10).
const BUDGET: Duration = Duration::from_secs(60);
/// One step's wait for something that should happen.
const T: Duration = Duration::from_secs(20);

/// `nestwork` as the user of `node`: its home, its Rayfish socket.
fn nestwork(node: &MeshNode, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
    cmd.args(args)
        .env("HOME", node.home().root().join("user home"))
        .env(NEST_HOME_ENV, node.home().paths().home())
        .env(NEST_RAY_SOCKET_ENV, node.ray().socket())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Run to the end. Async: the engines run on this test's runtime and must
/// keep answering while the child runs.
async fn run(node: &MeshNode, args: &[&str]) -> Output {
    tokio::time::timeout(T, nestwork(node, args).output())
        .await
        .unwrap_or_else(|_| panic!("nestwork {args:?} hung"))
        .expect("run nestwork")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Exit code 0, else fail with stderr.
fn ok(out: &Output, step: &str) -> String {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{step}: {}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

/// Echo server on `127.0.0.1:<ephemeral>` (a service on b).
async fn echo_server() -> u16 {
    let l = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

#[tokio::test]
async fn two_machines_end_to_end() {
    assert!(
        sftp_server_path().is_some(),
        "OpenSSH sftp-server not found: install it (Debian/Ubuntu: \
         `apt-get install openssh-sftp-server`; macOS ships /usr/libexec/sftp-server)"
    );
    let started = Instant::now();

    let (clip_a, clip_b) = (MemoryClipboard::new(), MemoryClipboard::new());
    let (ca, cb) = (clip_a.clone(), clip_b.clone());
    let (a, b) = mesh_pair(
        A,
        move |cfg| cfg.clip.clipboard = Arc::new(ca.clone()),
        B,
        move |cfg| cfg.clip.clipboard = Arc::new(cb.clone()),
    )
    .await;
    // a reaches b's mesh SSH by config: port and login user per endpoint id.
    let b_ep = endpoint_hex(B.seed);
    std::fs::write(
        a.home().paths().config_file(),
        format!(
            "[ssh.ports]\n{b_ep:?} = {}\n\n[ssh.users]\n{b_ep:?} = {MESH_USER:?}\n",
            b.ssh().port()
        ),
    )
    .unwrap();
    let mut steps = Vec::new();
    let mut lap = Instant::now();
    let mut done = |step: &'static str| {
        steps.push((step, lap.elapsed()));
        lap = Instant::now();
    };

    // 1. status: a's network, with b in it and online.
    let so = ok(&run(&a, &["status"]).await, "status");
    eprintln!("status:\n{so}");
    // Rayfish's own name for this machine (fake: "laptop") and a's endpoint id.
    assert!(
        so.starts_with(&format!("This machine: laptop ({})\n", short_hex(A.seed))),
        "{so}"
    );
    let row: Vec<&str> = so
        .lines()
        .find(|l| l.starts_with("home "))
        .unwrap_or_else(|| panic!("no network row:\n{so}"))
        .split_whitespace()
        .collect();
    // NETWORK ROLE ADDRESS PEERS ONLINE
    assert_eq!(
        (row[0], row[1], row[3], row[4]),
        ("home", "member", "1", "1"),
        "{so}"
    );
    let so = ok(&run(&a, &["peers"]).await, "peers");
    let b_row: Vec<&str> = so
        .lines()
        .find(|l| l.starts_with("b "))
        .unwrap_or_else(|| panic!("no row for b:\n{so}"))
        .split_whitespace()
        .collect();
    assert_eq!((b_row[1], b_row[5]), ("online", short_hex(B.seed).as_str()));
    assert!(b.ssh().recorded().connections == 0, "status needs no SSH");
    done("status");

    // 2. ls: a file made on b's side, over SFTP with b's real sftp-server.
    let body: Vec<u8> = b"line one\n\x00\x01\xff binary-safe\n".repeat(100);
    std::fs::create_dir(b.ssh_home().join("e2e dir")).unwrap();
    std::fs::write(b.ssh_home().join("e2e dir/notes.bin"), &body).unwrap();
    let out = run(&a, &["ls", "b:e2e dir"]).await;
    let so = ok(&out, "ls");
    eprintln!("ls:\n{so}");
    let lines: Vec<&str> = so.lines().collect();
    assert_eq!(lines.len(), 1, "{so}");
    assert!(lines[0].starts_with('-'), "{so}");
    assert!(lines[0].ends_with("  notes.bin"), "{so}");
    assert!(
        lines[0]
            .split_whitespace()
            .any(|f| f == body.len().to_string()),
        "size in {so}"
    );
    // First contact pins b's host key and says so.
    assert!(
        text(&out.stderr).contains("new host key"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(b.ssh().recorded().subsystems, ["sftp"]);
    done("ls");

    // 3. cat: the exact bytes (binary allowed explicitly).
    let out = run(&a, &["cat", "--binary", "b:e2e dir/notes.bin"]).await;
    ok(&out, "cat");
    assert_eq!(out.stdout, body);
    // Pinned key reused: no new-key notice.
    assert!(
        !text(&out.stderr).contains("new host key"),
        "{}",
        text(&out.stderr)
    );
    done("cat");

    // 4. exec: stdout, stderr apart, remote exit status; hostile args verbatim.
    let out = run(
        &a,
        &[
            "exec",
            "b",
            "--",
            "sh",
            "-c",
            "echo out; echo err >&2; exit 7",
        ],
    )
    .await;
    assert_eq!(out.status.code(), Some(7), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "out\n");
    assert!(text(&out.stderr).contains("err\n"), "{}", text(&out.stderr));
    let hostile = ["it's", "a\\b", "!x", "$HOME", "; echo pwned", "*"];
    let mut argv = vec!["exec", "b", "--", "printf", "[%s]\\n"];
    argv.extend(hostile);
    let so = ok(&run(&a, &argv).await, "exec quoting");
    let want: String = hostile.iter().map(|h| format!("[{h}]\n")).collect();
    assert_eq!(so, want);
    // One SSH login per command so far (ls, cat, two execs), all as alice.
    let rec = b.ssh().recorded();
    assert_eq!(rec.auth_attempts.len(), 4, "{rec:?}");
    assert!(
        rec.auth_attempts
            .iter()
            .all(|t| t.user == MESH_USER && t.accepted),
        "{rec:?}"
    );
    done("exec");

    // 5. clip push: refused until b approved a (by full fingerprint, with
    //    the CLI on b), then the text lands on b's clipboard.
    clip_a.copy("from a, ✓ e2e");
    let out = run(&a, &["clip", "push", "b"]).await;
    let se = text(&out.stderr);
    eprintln!("first push: {se}");
    assert_eq!(out.status.code(), Some(1), "{se}");
    assert!(se.contains("not approved by \"b\""), "{se}");
    let a_fp = a.fingerprint();
    assert!(se.contains(&format!("nestwork approve {a_fp}")), "{se}");
    assert!(clip_b.text().is_none());

    let so = ok(&run(&b, &["pending"]).await, "pending on b");
    assert!(so.contains(&a_fp), "{so}");
    let so = ok(
        &run(&b, &["approve", "--yes", &a_fp]).await,
        "approve a on b",
    );
    assert!(so.contains(&format!("Approved {a_fp} as \"a\".")), "{so}");

    // A manual push needs only b's approval of a (clip/sync.rs: the
    // receiving link server decides).
    let so = ok(&run(&a, &["clip", "push", "b"]).await, "clip push");
    let sent = "from a, ✓ e2e";
    assert_eq!(so, format!("Sent {} bytes to \"b\".\n", sent.len()));
    assert_eq!(clip_b.text().as_deref(), Some(sent));
    assert_eq!(b.engine().clip_status().received, 1);
    // Over mesh SSH streamlocal to b's link socket.
    // Both pushes (refused, then sent) reached b's link socket.
    let rec = b.ssh().recorded();
    assert_eq!(rec.direct_streamlocal.len(), 2, "{rec:?}");
    assert!(
        rec.direct_streamlocal
            .iter()
            .all(|p| p.ends_with("/.nestwork/run/link.sock")),
        "{rec:?}"
    );
    done("clip push");

    // 6. services <peer>: lists nothing until a approved b (the list comes
    //    from b's engine), then shows a port b really listens on (b's engine
    //    runs in this process, so its scan sees this listener).
    let lo = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = lo.local_addr().unwrap().port();
    let out = run(&a, &["services", "b"]).await;
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{se}");
    assert!(se.contains("not approved here; nothing was listed"), "{se}");
    let b_fp = b.fingerprint();
    assert!(se.contains(&format!("nestwork approve {b_fp}")), "{se}");
    assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
    let so = ok(&run(&a, &["pending"]).await, "pending on a");
    assert!(so.contains(&b_fp), "{so}");
    let so = ok(
        &run(&a, &["approve", "--yes", &b_fp]).await,
        "approve b on a",
    );
    assert!(so.contains(&format!("Approved {b_fp} as \"b\".")), "{so}");
    let so = ok(&run(&a, &["services", "b"]).await, "services b");
    eprintln!("services b:\n{so}");
    let header: Vec<&str> = so.lines().next().unwrap_or("").split_whitespace().collect();
    assert_eq!(header, ["PORT", "BIND", "PROCESS"], "{so}");
    let row = so
        .lines()
        .find(|l| l.starts_with(&format!("{port} ")))
        .unwrap_or_else(|| panic!("no row for {port}:\n{so}"));
    assert!(row.contains("loopback"), "{row}");
    drop(lo);
    done("services <peer>");

    // 7. forward: bytes both ways to a loopback-only service on b, on
    //    127.0.0.1 and ::1; Ctrl-C stops it cleanly.
    let echo = echo_server().await;
    let tcpip_before = b.ssh().recorded().direct_tcpip.len();
    let mut child = nestwork(&a, &["forward", &format!("b:{echo}"), "--local", "0"])
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let first = tokio::time::timeout(T, lines.next_line())
        .await
        .expect("no output")
        .unwrap()
        .expect("forward exited early");
    eprintln!("forward: {first}");
    let addr = first
        .strip_prefix("Forwarding ")
        .and_then(|r| r.split(' ').next())
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    assert!(addr.starts_with("127.0.0.1:"), "{first}");
    let local = addr.rsplit(':').next().unwrap();
    let v6 = format!("[::1]:{local}");
    assert!(
        first.contains(&format!("{addr} and {v6} to port {echo} on b")),
        "{first}"
    );
    let warning = tokio::time::timeout(T, lines.next_line())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        warning.as_deref(),
        Some("Other users of this machine can connect to it while it runs.")
    );
    for (i, target) in [addr.as_str(), v6.as_str()].into_iter().enumerate() {
        let mut s = tokio::net::TcpStream::connect(target).await.unwrap();
        let msg = format!("hello {i} \u{0}\u{ff}");
        s.write_all(msg.as_bytes()).await.unwrap();
        let mut back = vec![0u8; msg.len()];
        tokio::time::timeout(T, s.read_exact(&mut back))
            .await
            .expect("no echo")
            .unwrap();
        assert_eq!(back, msg.as_bytes(), "via {target}");
    }
    let rec = b.ssh().recorded();
    assert_eq!(rec.direct_tcpip.len() - tcpip_before, 2, "{rec:?}");
    assert!(
        rec.direct_tcpip[tcpip_before..]
            .iter()
            .all(|(h, p)| h == "127.0.0.1" && *p == u32::from(echo)),
        "{rec:?}"
    );
    let pid = child.id().unwrap().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = tokio::time::timeout(T, child.wait())
        .await
        .expect("forward did not stop")
        .unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(
        lines.next_line().await.unwrap().as_deref(),
        Some("Stopped.")
    );
    // The local port is free again.
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, local.parse::<u16>().unwrap()))
        .expect("forward port still bound after stop");
    done("forward");

    let total = started.elapsed();
    eprintln!("e2e steps: {steps:?}; total {total:?}");
    assert!(
        total < BUDGET,
        "took {total:?} (budget {BUDGET:?}): {steps:?}"
    );
}
