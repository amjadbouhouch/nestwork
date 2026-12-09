//! `nestwork invite`, `join`, `requests` and `ssh-access` run as a real
//! binary against the strict fake Rayfish daemon. Slice S2.
//!
//! Golden files live in `tests/golden/`. Regenerate after a deliberate output
//! change: `UPDATE_GOLDEN=1 cargo test -p nest-cli --test net_cmds`, then
//! review the diff.
//!
//! Windows (X-W2): the same tests against the fake's named pipe; the Unix
//! socket-owner checks stay Unix-only, and the operator hint has its
//! Windows wording.

use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nest_core::config::{NEST_HOME_ENV, NEST_RAY_SOCKET_ENV};
use nest_core::ray::mutate::{TRUST_USER_SOCKET_ENV, TRUST_USER_SOCKET_WARNING};
use nest_testkit::fake_ray::{
    Auth, FakeInvite, FakeRay, FakeStatus, Kind, Reply, endpoint_hex, endpoint_id, invite_code,
    ipv6, network, peer, short_hex,
};
use nest_testkit::fake_ray::{
    RayMessage as IpcMessage, RayPeerState as PeerState, RayRole as NetworkRole,
};
use nest_testkit::homes::TempHome;

struct Run<'a> {
    socket: &'a Path,
    trust_user_socket: bool,
    stdin: Option<String>,
}

impl<'a> Run<'a> {
    fn new(ray: &'a FakeRay) -> Self {
        Self {
            socket: ray.socket(),
            trust_user_socket: true,
            stdin: None,
        }
    }

    fn strict(mut self) -> Self {
        self.trust_user_socket = false;
        self
    }

    fn stdin(mut self, s: &str) -> Self {
        self.stdin = Some(s.to_owned());
        self
    }

    fn args(self, args: &[&str]) -> Output {
        let home = TempHome::new().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nestwork"));
        cmd.args(args)
            .env("HOME", home.root())
            .env(NEST_HOME_ENV, home.paths().home())
            .env(NEST_RAY_SOCKET_ENV, self.socket)
            .env_remove(TRUST_USER_SOCKET_ENV)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::piped());
        if self.trust_user_socket {
            cmd.env(TRUST_USER_SOCKET_ENV, "1");
        }
        let mut child = cmd.spawn().expect("run nestwork");
        {
            let mut input = child.stdin.take().unwrap();
            if let Some(s) = &self.stdin {
                input.write_all(s.as_bytes()).unwrap();
            }
        }
        child.wait_with_output().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// stderr without the test-override warning line (asserted on its own in
/// `trust_override_warns_on_stderr`).
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr)
        .lines()
        .filter(|l| *l != TRUST_USER_SOCKET_WARNING)
        .map(|l| format!("{l}\n"))
        .collect()
}

fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

fn assert_golden(name: &str, actual: &str) {
    let path = golden_path(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_GOLDEN=1)", path.display()));
    assert_eq!(actual, want, "output differs from {}", path.display());
}

/// Self = seed 1 ("laptop"), coordinator of "home", member of "work".
fn roster() -> FakeStatus {
    let mut boss = peer(4, Some("boss"), PeerState::Idle);
    boss.is_coordinator = true;
    let mut on_work = peer(2, Some("desktop"), PeerState::Idle);
    on_work.ipv6 = ipv6(2, 2);
    FakeStatus::new(1)
        .network(network(
            "home",
            NetworkRole::Coordinator,
            vec![
                peer(2, Some("desktop"), PeerState::Active),
                peer(3, None, PeerState::Idle),
                boss,
            ],
        ))
        .network(network("work", NetworkRole::Member, vec![on_work]))
}

fn fake() -> FakeRay {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster()));
    ray
}

fn changes(ray: &FakeRay) -> Vec<IpcMessage> {
    ray.take_requests()
        .into_iter()
        .filter(|m| {
            !matches!(
                m,
                IpcMessage::Status
                    | IpcMessage::FirewallShow
                    | IpcMessage::FirewallSshShow
                    | IpcMessage::Requests { .. }
                    | IpcMessage::InviteList { .. }
            )
        })
        .collect()
}

/// `text` without the warning's Windows-only line, so one golden file
/// serves every OS (the line is tested in open_cmds.rs).
fn os_neutral(text: &str) -> String {
    text.replace(
        "Windows file sharing and Remote Desktop, if they are turned on, are reachable too \
         (they ask for a password unless that was turned off).\n",
        "",
    )
}

/// Every `backticked` span of `text` (command hints).
fn command_hints(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

// ---------------------------------------------------------------------------
// invite

#[test]
fn invite_create_golden() {
    let ray = fake();
    let out = Run::new(&ray).args(&["invite", "create", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    // The fake mints the 1st code as invite_code(200, <self seed>, 1).
    let code = invite_code(200, 1, 1);
    assert_eq!(text.matches(&code).count(), 1, "code shown exactly once");
    assert!(!stderr(&out).contains(&code));
    assert_golden("invite-create.txt", &os_neutral(&text));
    // The invite, then the open (L2; tested in open_cmds.rs).
    match changes(&ray).as_slice() {
        [
            IpcMessage::InviteCreate {
                network,
                expires_secs,
                hostname,
                reusable,
            },
            IpcMessage::FirewallAdd { .. },
        ] => {
            assert_eq!(network, "home");
            assert_eq!(*expires_secs, 7 * 86_400);
            assert!(hostname.is_none() && !reusable);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn invite_create_options_reach_rayfish() {
    let ray = fake();
    let out = Run::new(&ray).args(&[
        "invite",
        "create",
        "home",
        "--expires",
        "12h",
        "--hostname",
        "printer",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("joins as \"printer\""));
    let out = Run::new(&ray).args(&["invite", "create", "home", "--reusable"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("reusable, expires in 30d"));
    let wire: Vec<(u64, Option<String>, bool)> = changes(&ray)
        .into_iter()
        .filter_map(|m| match m {
            IpcMessage::InviteCreate {
                expires_secs,
                hostname,
                reusable,
                ..
            } => Some((expires_secs, hostname, reusable)),
            IpcMessage::FirewallAdd { .. } => None,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        wire,
        [
            (43_200, Some("printer".into()), false),
            (30 * 86_400, None, true)
        ]
    );
    // Bad expiry: local error, nothing sent.
    let out = Run::new(&ray).args(&["invite", "create", "home", "--expires", "1w"]);
    assert_eq!(out.status.code(), Some(2), "usage error");
    assert!(stderr(&out).contains("invalid expiry"), "{}", stderr(&out));
    assert!(changes(&ray).is_empty());
}

#[test]
fn reusable_with_hostname_is_local_error() {
    let ray = fake();
    let out = Run::new(&ray).args(&[
        "invite",
        "create",
        "home",
        "--reusable",
        "--hostname",
        "printer",
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("cannot be used with"),
        "{}",
        stderr(&out)
    );
    assert_eq!(ray.connections(), 0);
}

#[test]
fn invite_list_golden() {
    let ray = fake();
    ray.add_invite("home", FakeInvite::pending("a1b2c3d4"));
    let mut used = FakeInvite::pending("b0b0b0b0").status("redeemed");
    used.redeemer = Some(short_hex(3));
    used.hostname = Some("printer".into());
    ray.add_invite("home", used);
    ray.add_invite("home", FakeInvite::pending("ffee0011").reusable());
    let out = Run::new(&ray).args(&["invite", "list", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("invite-list.txt", &stdout(&out));
}

#[test]
fn repeated_invite_revoke_reports_already_revoked() {
    let ray = fake();
    ray.add_invite("home", FakeInvite::pending("a1b2c3d4"));
    let first = Run::new(&ray).args(&["invite", "revoke", "home", "a1b2"]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(stdout(&first), "Revoked invite a1b2c3d4 on \"home\".\n");
    let second = Run::new(&ray).args(&["invite", "revoke", "home", "a1b2c3d4"]);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    assert_eq!(
        stdout(&second),
        "Invite a1b2c3d4 was already revoked; nothing to do.\n"
    );
    let revokes: Vec<IpcMessage> = changes(&ray);
    assert!(
        matches!(revokes.as_slice(), [IpcMessage::InviteRevoke { network, id }] if network == "home" && id == "a1b2c3d4"),
        "{revokes:?}"
    );
    let unknown = Run::new(&ray).args(&["invite", "revoke", "home", "deadbeef"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stderr(&unknown).contains("already removed, or never existed"));
    assert!(!stderr(&unknown).contains("panicked"));
}

// ---------------------------------------------------------------------------
// join

#[test]
fn invalid_truncated_or_too_long_invite_is_local_error_nothing_sent() {
    let ray = fake();
    let good = invite_code(200, 7, 9);
    let truncated = good[..good.len() - 2].to_owned();
    let too_long = format!("{good}{}", "2".repeat(121 - good.len()));
    let junk = format!("{}0OIl", &good[..30]);
    for code in [&truncated, &too_long, &junk] {
        let out = Run::new(&ray).stdin(&format!("{code}\n")).args(&["join"]);
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        let (o, e) = (stdout(&out), stderr(&out));
        assert!(e.contains("invalid invite code"), "{e}");
        assert!(
            !e.contains(&code[..12]) && !o.contains(&code[..12]),
            "code echoed: {e}"
        );
    }
    // Empty stdin.
    let out = Run::new(&ray).args(&["join"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("invalid invite code: empty"));
    assert_eq!(ray.connections(), 0, "nothing may reach the daemon");
}

#[test]
fn join_from_stdin_golden() {
    let ray = fake();
    // Rayfish lists the joined network from then on; `join` opens it (L2).
    ray.on(
        Kind::status(),
        Reply::status(roster().network(network("office", NetworkRole::Member, vec![]))),
    );
    ray.once(
        Kind::of(&join_sample()),
        Reply::joined("office", ipv6(9, 1)),
    );
    let code = invite_code(200, 7, 9);
    let out =
        Run::new(&ray)
            .stdin(&format!("  {code}  \n"))
            .args(&["join", "--hostname", "laptop-2"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!stdout(&out).contains(&code) && !stderr(&out).contains(&code));
    assert_golden("join.txt", &os_neutral(&stdout(&out)));
    match changes(&ray).as_slice() {
        [
            IpcMessage::Join {
                network_key,
                hostname,
                invite,
                coordinator,
                ..
            },
            IpcMessage::FirewallAdd { .. },
        ] => {
            assert_eq!(network_key, &endpoint_hex(200));
            assert_eq!(hostname.as_deref(), Some("laptop-2"));
            assert_eq!(invite.as_deref(), Some(&[9u8; 16][..]));
            assert_eq!(coordinator.map(|c| c.to_string()), Some(endpoint_hex(7)));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn join_accepts_a_code_piped_with_a_byte_order_mark() {
    // Windows PowerShell 5.1 can pipe "\u{feff}" first and ends lines in CRLF.
    let ray = fake();
    ray.on(
        Kind::status(),
        Reply::status(roster().network(network("office", NetworkRole::Member, vec![]))),
    );
    ray.once(
        Kind::of(&join_sample()),
        Reply::joined("office", ipv6(9, 1)),
    );
    let code = invite_code(200, 7, 9);
    let out = Run::new(&ray)
        .stdin(&format!("\u{feff}{code}\r\n"))
        .args(&["join"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!stdout(&out).contains(&code) && !stderr(&out).contains(&code));
    match changes(&ray).as_slice() {
        [
            IpcMessage::Join { network_key, .. },
            IpcMessage::FirewallAdd { .. },
        ] => {
            assert_eq!(network_key, &endpoint_hex(200));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn expired_or_used_invite_passes_daemon_error_through() {
    let ray = fake();
    ray.once(
        Kind::of(&join_sample()),
        Reply::error("join denied: invite rejected: invite expired"),
    );
    let code = invite_code(200, 7, 9);
    let out = Run::new(&ray).stdin(&code).args(&["join"]);
    assert_eq!(out.status.code(), Some(1));
    let e = stderr(&out);
    assert_eq!(
        e,
        "nestwork: Rayfish: join denied: invite rejected: invite expired\n"
    );
    assert!(!e.contains(&code));
}

fn join_sample() -> IpcMessage {
    IpcMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    }
}

// ---------------------------------------------------------------------------
// socket and permission

#[cfg(unix)]
#[test]
fn socket_owned_by_non_root_refuses_mutation_but_reads_work() {
    let ray = fake();
    if std::fs::metadata(ray.socket()).unwrap().uid() == 0 {
        eprintln!("skipped: running as root");
        return;
    }
    ray.set_pending("home", vec![(5, Some("newbox"))]);
    let out = Run::new(&ray).strict().args(&["invite", "create", "home"]);
    assert_eq!(out.status.code(), Some(1));
    let e = stderr(&out);
    assert!(e.contains("refusing to send a change to Rayfish"), "{e}");
    assert!(e.contains("not root"), "{e}");
    let out = Run::new(&ray)
        .strict()
        .args(&["requests", "accept", "home", "newbox"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(changes(&ray).is_empty(), "no change sent");
    // Reads work without the override.
    let out = Run::new(&ray).strict().args(&["requests", "list", "home"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("newbox"));
    let out = Run::new(&ray).strict().args(&["ssh-access", "status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

#[cfg(unix)]
#[test]
fn symlinked_socket_is_refused() {
    let ray = fake();
    let dir = TempHome::new().unwrap();
    let link = dir.root().join("r.sock");
    std::os::unix::fs::symlink(ray.socket(), &link).unwrap();
    let out = Run {
        socket: &link,
        trust_user_socket: true,
        stdin: None,
    }
    .args(&["ssh-access", "grant", "home", "desktop"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("is a symbolic link"),
        "{}",
        stderr(&out)
    );
    assert!(changes(&ray).is_empty());
}

#[test]
fn operator_not_set_gives_permission_hint() {
    let ray = fake();
    ray.set_auth(Auth::NotOperator);
    let out = Run::new(&ray).args(&["invite", "create", "home"]);
    assert_eq!(out.status.code(), Some(1));
    #[cfg(unix)]
    assert_eq!(
        stderr(&out),
        "nestwork: Rayfish refused the request: permission denied. This user is not a \
         Rayfish operator. Run `sudo ray set-operator $USER` once on this machine, then try \
         again.\n"
    );
    // Windows: the fake refuses with the Windows service's text
    // (rf:src/daemon/ipc_dispatch.rs:140-145); the hint names an
    // Administrator terminal, never sudo.
    #[cfg(windows)]
    assert_eq!(
        stderr(&out),
        "nestwork: Rayfish refused the request: permission denied. This user is not a \
         Rayfish operator. In a terminal opened as Administrator, run `ray set-operator \
         <your Windows user name>` once on this machine, then try again.\n"
    );
    ray.set_auth(Auth::AppOtherUser);
    let out = Run::new(&ray).args(&["ssh-access", "grant", "home", "desktop"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("Connect the Rayfish app as this user"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn unknown_network_is_clear_error() {
    let ray = fake();
    for args in [
        &["invite", "create", "hmoe"][..],
        &["requests", "list", "hmoe"],
        &["ssh-access", "grant", "hmoe", "desktop"],
    ] {
        let out = Run::new(&ray).args(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(
            stderr(&out),
            "nestwork: no network named \"hmoe\" on this machine; its networks: \"home\", \"work\"\n"
        );
    }
    assert!(changes(&ray).is_empty());
}

// ---------------------------------------------------------------------------
// requests

#[test]
fn requests_list_golden_and_accept_deny() {
    let ray = fake();
    ray.set_pending("home", vec![(5, Some("newbox")), (6, None)]);
    let out = Run::new(&ray).args(&["requests", "list"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("requests-list.txt", &stdout(&out));

    let out = Run::new(&ray).args(&["requests", "accept", "home", "newbox"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "Accepted request {0} (claimed name \"newbox\") on \"home\".\n\
             Rayfish: accepted {0} — they'll join shortly\n",
            short_hex(5)
        )
    );
    let out = Run::new(&ray).args(&["requests", "deny", "home", &short_hex(6)]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let sent = changes(&ray);
    match sent.as_slice() {
        [
            IpcMessage::AcceptRequest { network: n1, id: a },
            IpcMessage::DenyRequest { network: n2, id: d },
        ] => {
            assert_eq!((n1.as_str(), a.as_str()), ("home", short_hex(5).as_str()));
            assert_eq!((n2.as_str(), d.as_str()), ("home", short_hex(6).as_str()));
        }
        other => panic!("{other:?}"),
    }
    let out = Run::new(&ray).args(&["requests", "list", "home"]);
    assert_eq!(stdout(&out), "No pending join requests.\n");
}

// ---------------------------------------------------------------------------
// ssh-access

#[test]
fn ssh_access_status_off_golden() {
    let ray = fake();
    let out = Run::new(&ray).args(&["ssh-access", "status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("ssh-access-off.txt", &stdout(&out));
}

#[test]
fn ssh_access_grant_remove_and_status_golden() {
    let ray = fake();
    ray.set_ssh(true, 2222);
    let out = Run::new(&ray).args(&["ssh-access", "grant", "home", "desktop", "-u", "alice,bob"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "desktop ({}, on home, work) may now log in over mesh SSH on \"home\" as alice, bob.\n\
             Rayfish keeps this grant per Rayfish user: every device of the same user may log in \
             too, including devices paired later.\n",
            short_hex(2)
        )
    );
    let out = Run::new(&ray).args(&["ssh-access", "grant", "home", &short_hex(3), "--user", "*"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("That includes root."));
    let out = Run::new(&ray).args(&["ssh-access", "status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_golden("ssh-access-on.txt", &stdout(&out));
    let out = Run::new(&ray).args(&["ssh-access", "remove", "home", &ipv6(1, 2).to_string()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let wire: Vec<(String, Vec<String>, bool)> = changes(&ray)
        .into_iter()
        .map(|m| match m {
            IpcMessage::FirewallSshAllow {
                network,
                peer,
                users,
                allow,
            } => {
                assert_eq!(network, "home");
                (peer, users, allow)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        wire,
        [
            (endpoint_hex(2), vec!["alice".into(), "bob".into()], true),
            (endpoint_hex(3), vec!["*".into()], true),
            (endpoint_hex(2), vec![], false),
        ]
    );
}

#[test]
fn every_peer_argument_goes_as_endpoint_id() {
    // Hostname, short id, full id and mesh IPv6 all go to Rayfish as the full
    // endpoint id; the strict fake resolves only what Rayfish resolves.
    let ray = fake();
    for who in [
        "desktop".to_owned(),
        short_hex(2),
        endpoint_hex(2),
        ipv6(1, 2).to_string(),
    ] {
        let out = Run::new(&ray).args(&["ssh-access", "grant", "home", &who]);
        assert_eq!(out.status.code(), Some(0), "{who}: {}", stderr(&out));
    }
    for m in changes(&ray) {
        match m {
            IpcMessage::FirewallSshAllow { peer, .. } => assert_eq!(peer, endpoint_hex(2)),
            other => panic!("{other:?}"),
        }
    }
    // Ambiguous or unknown names stop before anything is sent.
    let out = Run::new(&ray).args(&["ssh-access", "grant", "home", "nas"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(changes(&ray).is_empty());
}

#[test]
fn no_peer_name_in_pasteable_hint() {
    let evil = "x$(touch${IFS}pwned)";
    let st = FakeStatus::new(1).network(network(
        evil,
        NetworkRole::Coordinator,
        vec![peer(2, Some(evil), PeerState::Active)],
    ));
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(st));
    ray.set_pending(evil, vec![(5, Some(evil))]);
    let outputs = [
        Run::new(&ray).args(&["ssh-access", "grant", evil, evil]),
        Run::new(&ray).args(&["ssh-access", "status"]),
        Run::new(&ray).args(&["requests", "list"]),
        Run::new(&ray).args(&["invite", "create", evil]),
        Run::new(&ray).args(&["invite", "create", "nope"]),
    ];
    for out in outputs {
        let all = format!("{}{}", stdout(&out), stderr(&out));
        assert!(
            all.contains("touch"),
            "the name should show as a label: {all}"
        );
        for hint in command_hints(&all) {
            assert!(
                !hint.contains("touch"),
                "peer text in a command hint: {all}"
            );
        }
    }
}

#[test]
fn join_takes_no_code_on_the_command_line() {
    let ray = fake();
    let code = invite_code(200, 7, 9);
    let out = Run::new(&ray).args(&["join", &code]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert_eq!(ray.connections(), 0);
    let help = Run::new(&ray).args(&["join", "--help"]);
    assert!(
        stdout(&help).contains("read from standard input"),
        "{}",
        stdout(&help)
    );
}

#[test]
fn trust_override_warns_on_stderr() {
    let ray = fake();
    let out = Run::new(&ray).args(&["ssh-access", "status"]);
    assert_eq!(out.status.code(), Some(0));
    let raw = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(raw, format!("{TRUST_USER_SOCKET_WARNING}\n"));
    let out = Run::new(&ray).strict().args(&["ssh-access", "status"]);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn lookup_misses_exit_1_usage_errors_exit_2() {
    let ray = fake();
    ray.add_invite("home", FakeInvite::pending("a1b2c3d4"));
    let miss = Run::new(&ray).args(&["invite", "revoke", "home", "deadbeef"]);
    assert_eq!(miss.status.code(), Some(1), "{}", stderr(&miss));
    let off_net = Run::new(&ray).args(&["ssh-access", "grant", "work", &short_hex(3)]);
    assert_eq!(off_net.status.code(), Some(1), "{}", stderr(&off_net));
    let bad_id = Run::new(&ray).args(&["invite", "revoke", "home", "not-hex"]);
    assert_eq!(bad_id.status.code(), Some(2), "{}", stderr(&bad_id));
    let bad_user = Run::new(&ray).args(&["ssh-access", "grant", "home", "desktop", "-u", "a b"]);
    assert_eq!(bad_user.status.code(), Some(2), "{}", stderr(&bad_user));
}

/// desktop (2) is a device of Rayfish user 9; laptop-2 (5) is another device
/// of the same user, on "home" too.
fn paired_roster() -> FakeStatus {
    let mut desktop = peer(2, Some("desktop"), PeerState::Active);
    desktop.user_identity = Some(endpoint_id(9));
    let mut other = peer(5, Some("laptop-2"), PeerState::Idle);
    other.user_identity = Some(endpoint_id(9));
    FakeStatus::new(1).network(network(
        "home",
        NetworkRole::Coordinator,
        vec![desktop, other],
    ))
}

#[test]
fn ssh_grant_says_every_device_of_the_user_is_covered() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(paired_roster()));
    ray.set_ssh(true, 22);
    let out = Run::new(&ray).args(&["ssh-access", "grant", "home", "desktop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("every device of the same user may log in too"),
        "{}",
        stdout(&out)
    );
    // Rayfish stored the user identity, not the device.
    assert_eq!(
        ray.ssh_grants(),
        [("home".to_owned(), vec![(endpoint_hex(9), vec![])])]
    );
}

#[test]
fn ssh_status_matches_grants_by_user_identity() {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(paired_roster()));
    ray.set_ssh(true, 22);
    ray.add_ssh_grant("home", &endpoint_hex(9), vec![]);
    let out = Run::new(&ray).args(&["ssh-access", "status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!(
            "Rayfish user of desktop ({}, on home), laptop-2 ({}, on home)",
            short_hex(2),
            short_hex(5)
        )),
        "{text}"
    );
    assert!(!text.contains("not on your networks"), "{text}");
}

#[test]
fn ssh_remove_by_stored_user_identity_no_machine_shows() {
    let ray = fake();
    ray.set_ssh(true, 22);
    ray.add_ssh_grant("home", &endpoint_hex(9), vec![]);
    // The user learns the id from `status`, not from the test: take it from there.
    let out = Run::new(&ray).args(&["ssh-access", "status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    let shown = text
        .split_whitespace()
        .find(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| {
            panic!("status must show the full id of a grant no machine shows: {text}")
        })
        .to_owned();
    assert!(text.contains("not on your networks now"), "{text}");
    let out = Run::new(&ray).args(&["ssh-access", "remove", "home", &shown]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(ray.ssh_grants().is_empty());
    let wire: Vec<String> = changes(&ray)
        .into_iter()
        .filter_map(|m| match m {
            IpcMessage::FirewallSshAllow {
                peer, allow: false, ..
            } => Some(peer),
            _ => None,
        })
        .collect();
    assert_eq!(wire, [endpoint_hex(9)]);
}
