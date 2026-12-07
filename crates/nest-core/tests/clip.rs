//! Clipboard between engines (slice S8), end to end: real engines in temp
//! homes, each reachable over a testkit SSH server on `::1` whose home holds
//! `.nestwork` (a symlink to the engine's home), so the dial helper finds
//! `run/link.sock` exactly as on a real peer; a fake Rayfish per engine lists
//! the others. Clipboards are `MemoryClipboard`s. No Rayfish, no sudo, no
//! network beyond `::1`, no real clipboard.

use std::net::Ipv6Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::approvals::PeerClaim;
use nest_core::clip::{ClipOptions, ClipSettings, MAX_TEXT, MemoryClipboard};
use nest_core::engine::Engine;
use nest_core::files::FilesOptions;
use nest_core::identity::{Identity, PublicKey};
use nest_core::link::{DialOptions, Dialer, LinkConfig, LocalInfo};
use nest_core::ray::{Machine, MachineNetwork, Online, RayClient};
use nest_core::ssh::ConnectOptions;
use nest_testkit::fake_ray::{
    FakeRay, FakeStatus, Kind, RayPeerState, RayRole, Reply, endpoint_hex, network, peer,
};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{TestSshServer, sftp_server_path};
use nest_testkit::two_engines::TestEngine;
use tokio::net::{TcpListener, UnixListener};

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

const USER: &str = "alice";
/// Watcher timing in tests: fast, but a copy must still sit for a few polls.
const POLL: Duration = Duration::from_millis(40);
const DEBOUNCE: Duration = Duration::from_millis(150);
/// Generous wait for something that should happen (loaded machines).
const WAIT: Duration = Duration::from_secs(20);

fn dial_options(deadline: Duration) -> DialOptions {
    DialOptions {
        ssh: ConnectOptions {
            user: Some(USER.into()),
            connect_timeout: Duration::from_secs(4),
            op_timeout: Duration::from_secs(4),
            ..ConnectOptions::default()
        },
        files: FilesOptions {
            request_timeout: Duration::from_secs(4),
            deadline: Duration::from_secs(5),
        },
        link: LinkConfig {
            handshake_timeout: Duration::from_secs(4),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            ..LinkConfig::default()
        },
        deadline,
    }
}

/// A machine in the roster: Rayfish seed and name.
#[derive(Clone, Copy)]
struct Spec {
    seed: u8,
    name: &'static str,
}

const A: Spec = Spec { seed: 1, name: "a" };
const B: Spec = Spec { seed: 2, name: "b" };
/// A machine Rayfish lists as online whose mesh SSH accepts TCP and then
/// never says a word (hung host).
const DEAD: Spec = Spec {
    seed: 3,
    name: "dead",
};

/// One engine reachable over mesh SSH.
struct Node {
    eng: Option<TestEngine>,
    spec: Spec,
    opts: NodeOpts,
    clip: MemoryClipboard,
    ssh: TestSshServer,
    _ssh_root: tempfile::TempDir,
    ray: FakeRay,
}

/// How a node's engine runs.
#[derive(Clone)]
struct NodeOpts {
    deadline: Duration,
    debounce: Duration,
    clip: MemoryClipboard,
}

impl NodeOpts {
    fn new(deadline: Duration) -> Self {
        Self {
            deadline,
            debounce: DEBOUNCE,
            clip: MemoryClipboard::new(),
        }
    }
}

impl Node {
    fn engine(&self) -> &Engine {
        self.eng.as_ref().expect("engine running").engine()
    }

    fn fingerprint(&self) -> String {
        self.eng.as_ref().expect("engine running").fingerprint()
    }

    fn key(&self) -> PublicKey {
        self.engine().identity().public_key()
    }

    /// Stop the engine, run `between` on its home, start it again (same
    /// home, clipboard, Rayfish and SSH server).
    async fn restart(&mut self, between: impl FnOnce(&TempHome)) {
        let home = self.eng.take().expect("engine running").stop().await;
        between(&home);
        self.eng = Some(start_engine(home, self.spec, &self.ray, &self.opts).await);
    }
}

/// Rayfish as `me` sees it: every other spec online at `::1`.
fn roster(me: Spec, all: &[Spec]) -> FakeStatus {
    let peers = all
        .iter()
        .filter(|s| s.seed != me.seed)
        .map(|s| {
            let mut p = peer(s.seed, Some(s.name), RayPeerState::Active);
            p.ipv6 = Ipv6Addr::LOCALHOST;
            p
        })
        .collect();
    FakeStatus::new(me.seed).network(network("home", RayRole::Member, peers))
}

async fn start_engine(home: TempHome, me: Spec, ray: &FakeRay, opts: &NodeOpts) -> TestEngine {
    let ray_socket = ray.socket().to_owned();
    let opts = opts.clone();
    TestEngine::start_with(home, me.name, move |cfg| {
        cfg.ray = RayClient::new(ray_socket).with_timeout(Duration::from_secs(3));
        cfg.local = Some(LocalInfo {
            name: me.name.to_owned(),
            endpoint_id: endpoint_hex(me.seed),
        });
        cfg.clip = ClipOptions {
            clipboard: Arc::new(opts.clip),
            poll_interval: POLL,
            debounce: opts.debounce,
            dial: dial_options(opts.deadline),
        };
    })
    .await
    .unwrap()
}

async fn start_node(me: Spec, all: &[Spec], deadline: Duration) -> Node {
    start_node_with(me, all, NodeOpts::new(deadline)).await
}

async fn start_node_with(me: Spec, all: &[Spec], opts: NodeOpts) -> Node {
    let ray = FakeRay::start();
    ray.on(Kind::status(), Reply::status(roster(me, all)));
    let eng = start_engine(TempHome::new().unwrap(), me, &ray, &opts).await;
    // The SSH login's home: `.nestwork` there is this engine's home, as on a
    // real machine where the engine runs with the default `~/.nestwork`.
    let ssh_root = tempfile::Builder::new().prefix("ssh").tempdir().unwrap();
    std::os::unix::fs::symlink(eng.paths().home(), ssh_root.path().join(".nestwork")).unwrap();
    let ssh = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(ssh_root.path())
        .start()
        .await
        .unwrap();
    Node {
        eng: Some(eng),
        spec: me,
        clip: opts.clip.clone(),
        opts,
        ssh,
        _ssh_root: ssh_root,
        ray,
    }
}

/// `[ssh.ports]` in `node`'s config.toml: how it reaches each peer.
fn write_ports(node: &Node, ports: &[(Spec, u16)]) {
    let mut text = String::from("[ssh.ports]\n");
    for (s, port) in ports {
        text.push_str(&format!("{:?} = {port}\n", endpoint_hex(s.seed)));
    }
    std::fs::write(node.engine().paths().config_file(), text).unwrap();
}

/// Approve `key` (claimed endpoint id of `spec`) on `on`, as `nestwork approve` would.
async fn approve_key(on: &Node, key: PublicKey, spec: Spec) {
    let claim = PeerClaim {
        key,
        name: spec.name.to_owned(),
        endpoint_id: endpoint_hex(spec.seed),
    };
    on.engine()
        .approvals()
        .store()
        .update(move |d, now| {
            d.admit(&claim, now);
            d.approve(&claim.key, None, now)?;
            Ok(((), true))
        })
        .await
        .unwrap();
}

struct Mesh {
    a: Node,
    b: Node,
}

/// Engines a and b, each reachable from the other, not approved yet.
async fn mesh() -> Mesh {
    let o = NodeOpts::new(Duration::from_secs(10));
    mesh_with(o.clone(), NodeOpts::new(o.deadline)).await
}

async fn mesh_with(a: NodeOpts, b: NodeOpts) -> Mesh {
    let all = [A, B];
    let a = start_node_with(A, &all, a).await;
    let b = start_node_with(B, &all, b).await;
    write_ports(&a, &[(B, b.ssh.port())]);
    write_ports(&b, &[(A, a.ssh.port())]);
    Mesh { a, b }
}

/// a and b, each approved on the other.
async fn approved_mesh() -> Mesh {
    approve_both(mesh().await).await
}

async fn approve_both(m: Mesh) -> Mesh {
    approve_key(&m.a, m.b.key(), B).await;
    approve_key(&m.b, m.a.key(), A).await;
    m
}

async fn eventually(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// Let the watchers run for `polls` debounce periods.
async fn settle(polls: u32) {
    tokio::time::sleep(DEBOUNCE * polls + POLL * polls).await;
}

// ---------------------------------------------------------------------------
// Done when: A → B by push, B → A by pull, no echo
// ---------------------------------------------------------------------------

#[tokio::test]
async fn push_moves_text_a_to_b_and_pull_moves_it_b_to_a() {
    need_sftp_server!();
    let m = approved_mesh().await;

    m.a.clip.copy("from a");
    let r = m.a.engine().clip_push("b").await.unwrap();
    assert_eq!((r.peer.as_str(), r.bytes), ("b", 6));
    assert_eq!(m.b.clip.text().as_deref(), Some("from a"));
    assert_eq!(m.b.engine().clip_status().received, 1);

    m.b.clip.copy("from b");
    let r = m.a.engine().clip_pull("b").await.unwrap();
    assert_eq!((r.peer.as_str(), r.bytes), ("b", 6));
    assert_eq!(m.a.clip.text().as_deref(), Some("from b"));

    // The link really ran over mesh SSH streamlocal to b's link.sock.
    let rec = m.b.ssh.recorded();
    assert_eq!(rec.direct_streamlocal.len(), 2, "{rec:?}");
    assert!(
        rec.direct_streamlocal[0].ends_with("/.nestwork/run/link.sock"),
        "{rec:?}"
    );

    // No echo: nothing went back, nothing else was written.
    settle(4).await;
    assert_eq!(m.a.clip.writes(), vec!["from b".to_owned()]);
    assert_eq!(m.b.clip.writes(), vec!["from a".to_owned()]);
    assert_eq!(m.a.ssh.recorded().connections, 0);
}

// ---------------------------------------------------------------------------
// What is (not) sent
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_clipboard_sends_nothing() {
    need_sftp_server!();
    let m = approved_mesh().await;
    for copy in [None, Some("")] {
        if let Some(t) = copy {
            m.a.clip.copy(t);
        }
        let err = m.a.engine().clip_push("b").await.unwrap_err();
        assert!(matches!(err, NestError::Clipboard(_)), "{err}");
        assert!(err.to_string().contains("empty or holds no text"), "{err}");
    }
    // Nothing was even dialed.
    assert_eq!(m.b.ssh.recorded().connections, 0);
    assert!(m.b.clip.writes().is_empty());
}

#[tokio::test]
async fn non_text_clipboard_sends_nothing_and_logs_no_errors() {
    need_sftp_server!();
    let m = approved_mesh().await;
    m.a.clip.copy_non_text();
    let err = m.a.engine().clip_push("b").await.unwrap_err();
    assert!(matches!(err, NestError::Clipboard(_)), "{err}");

    // Auto mode: an image copy is skipped quietly.
    m.a.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("before");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("before")).await);
    m.a.clip.copy_non_text();
    settle(6).await;
    let s = m.a.engine().clip_status();
    assert_eq!(s.sent, 1);
    assert_eq!(s.last_error, None);
    assert_eq!(m.b.clip.writes(), vec!["before".to_owned()]);
}

#[tokio::test]
async fn text_of_exactly_256_kib_is_sent_and_one_byte_more_is_not() {
    need_sftp_server!();
    let m = approved_mesh().await;
    let max = "é".repeat(MAX_TEXT / 2);
    assert_eq!(max.len(), 256 * 1024);
    m.a.clip.copy(max.clone());
    let r = m.a.engine().clip_push("b").await.unwrap();
    assert_eq!(r.bytes, MAX_TEXT as u64);
    assert_eq!(m.b.clip.text().as_deref(), Some(max.as_str()));

    let over = format!("{max}x");
    m.a.clip.copy(over.clone());
    let err = m.a.engine().clip_push("b").await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, NestError::Clipboard(_)), "{msg}");
    assert!(msg.contains("262145 bytes"), "{msg}");
    assert_eq!(m.b.clip.writes().len(), 1);

    // Pull: b's oversized clipboard is refused at the source.
    m.b.clip.copy(over);
    let err = m.a.engine().clip_pull("b").await.unwrap_err();
    assert!(err.to_string().contains("262145 bytes"), "{err}");
    assert_eq!(m.a.clip.writes().len(), 0);
}

#[tokio::test]
async fn concealed_copy_is_never_sent_even_in_auto_mode() {
    need_sftp_server!();
    let m = approved_mesh().await;
    m.a.clip.copy_concealed("hunter2-secret");
    let err = m.a.engine().clip_push("b").await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("concealed") && !msg.contains("hunter2"),
        "{msg}"
    );

    m.a.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("visible one");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("visible one")).await);
    m.a.clip.copy_concealed("hunter2-secret");
    settle(6).await;
    // The watcher is alive (it sends the next plain copy) yet never sent the secret.
    m.a.clip.copy("visible two");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("visible two")).await);
    assert!(
        !m.b.clip.writes().iter().any(|w| w.contains("hunter2")),
        "{:?}",
        m.b.clip.writes().len()
    );

    // Pull of a concealed copy is refused by its owner.
    m.b.clip.copy_concealed("hunter2-secret");
    let err = m.a.engine().clip_pull("b").await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("concealed") && !msg.contains("hunter2"),
        "{msg}"
    );
}

// ---------------------------------------------------------------------------
// Approval
// ---------------------------------------------------------------------------

#[tokio::test]
async fn not_approved_on_the_remote_names_this_machines_fingerprint() {
    need_sftp_server!();
    let m = mesh().await;
    m.a.clip.copy("hello");
    let err = m.a.engine().clip_push("b").await.unwrap_err();
    match &err {
        NestError::NotApproved { peer, fingerprint } => {
            assert_eq!(peer, "b");
            assert_eq!(fingerprint, &m.a.fingerprint());
        }
        other => panic!("{other}"),
    }
    let msg = err.to_string();
    assert!(
        msg.contains(&format!("run `nestwork approve {}`", m.a.fingerprint())),
        "{msg}"
    );
    assert!(m.b.clip.writes().is_empty());
    // b lists a as pending, so the hint works.
    let pending = m.b.engine().pending().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].fingerprint, m.a.fingerprint());
    m.b.engine()
        .approve(&m.a.fingerprint(), None)
        .await
        .unwrap();
    m.a.engine().clip_push("b").await.unwrap();
    assert_eq!(m.b.clip.text().as_deref(), Some("hello"));
}

#[tokio::test]
async fn auto_mode_sends_only_to_engines_approved_here() {
    need_sftp_server!();
    // b approved a (so b would accept), but a never approved b.
    let m = mesh().await;
    approve_key(&m.b, m.a.key(), A).await;
    m.a.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("for approved only");
    settle(8).await;
    assert!(m.b.clip.writes().is_empty());
    assert_eq!(m.a.engine().clip_status().sent, 0);
}

#[tokio::test]
async fn auto_mode_checks_the_key_not_the_endpoint_id() {
    need_sftp_server!();
    // b approved a, so b would accept. On a, b's endpoint id is approved,
    // but with another engine's key: the engine answering there is not it.
    let m = mesh().await;
    approve_key(&m.b, m.a.key(), A).await;
    approve_key(&m.a, Identity::generate().unwrap().public_key(), B).await;
    m.a.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("for the approved key only");
    assert!(
        eventually(WAIT, || m.a.engine().clip_status().last_error.is_some()).await,
        "a never tried b"
    );
    let err = m.a.engine().clip_status().last_error.unwrap();
    assert!(err.contains("not approved here"), "{err}");
    assert!(err.contains(&m.b.fingerprint()), "{err}");
    assert!(
        m.b.ssh.recorded().connections >= 1,
        "the endpoint-id filter passed b"
    );
    settle(4).await;
    assert!(m.b.clip.writes().is_empty());
    assert_eq!(m.a.engine().clip_status().sent, 0);
}

#[tokio::test]
async fn pull_refuses_text_from_an_engine_not_approved_here() {
    need_sftp_server!();
    // b approved a (so b serves a), but a never approved b.
    let m = mesh().await;
    approve_key(&m.b, m.a.key(), A).await;
    m.b.clip.copy("from an engine a does not trust");
    let err = m.a.engine().clip_pull("b").await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, NestError::Clipboard(_)), "{msg}");
    assert!(msg.contains("not approved here"), "{msg}");
    assert!(
        msg.contains(&format!("run `nestwork approve {}`", m.b.fingerprint())),
        "{msg}"
    );
    assert!(m.a.clip.writes().is_empty());
    assert_eq!(m.a.engine().clip_status().received, 0);
    // b is now pending on a, so the hint works; after it, the pull does.
    let pending = m.a.engine().pending().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].fingerprint, m.b.fingerprint());
    m.a.engine()
        .approve(&m.b.fingerprint(), None)
        .await
        .unwrap();
    m.a.engine().clip_pull("b").await.unwrap();
    assert_eq!(
        m.a.clip.text().as_deref(),
        Some("from an engine a does not trust")
    );
}

#[tokio::test]
async fn without_a_concealed_check_the_clipboard_is_shared_only_in_auto_mode() {
    need_sftp_server!();
    // b's OS cannot tell password-manager copies apart (Linux).
    let d = Duration::from_secs(10);
    let b = NodeOpts {
        clip: MemoryClipboard::new().without_concealed_check(),
        ..NodeOpts::new(d)
    };
    let m = approve_both(mesh_with(NodeOpts::new(d), b).await).await;
    assert!(!m.b.engine().clip_status().concealed_check);
    m.b.clip.copy("maybe a password");
    let err = m.a.engine().clip_pull("b").await.unwrap_err();
    let msg = err.to_string();
    // The hint is a's own text for b's SharingOff code.
    assert!(matches!(err, NestError::Clipboard(_)), "{msg}");
    assert!(msg.contains("clipboard sharing is off on \"b\""), "{msg}");
    assert!(
        msg.contains("run `nestwork clip auto on` on that machine"),
        "{msg}"
    );
    assert!(!msg.contains("maybe a password"), "{msg}");
    assert!(m.a.clip.writes().is_empty());
    // Auto mode on there: approved machines may read it.
    m.b.engine().clip_auto(true).await.unwrap();
    m.a.engine().clip_pull("b").await.unwrap();
    assert_eq!(m.a.clip.text().as_deref(), Some("maybe a password"));

    // a has the check (macOS): it serves approved machines with auto off.
    assert!(m.a.engine().clip_status().concealed_check);
    assert!(!m.a.engine().clip_status().auto);
    m.a.clip.copy("from a mac");
    m.b.engine().clip_pull("a").await.unwrap();
    assert_eq!(m.b.clip.text().as_deref(), Some("from a mac"));
}

// ---------------------------------------------------------------------------
// Auto mode: echo, duplicates, ordering, off
// ---------------------------------------------------------------------------

#[tokio::test]
async fn same_text_twice_is_sent_once() {
    need_sftp_server!();
    let m = approved_mesh().await;
    m.a.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("twice");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("twice")).await);
    m.a.clip.copy("twice");
    settle(6).await;
    m.a.clip.copy("twice");
    settle(6).await;
    assert_eq!(m.b.clip.writes(), vec!["twice".to_owned()]);
    assert_eq!(m.a.engine().clip_status().sent, 1);
    // A later copy of the same text, after another one, is a new copy.
    m.a.clip.copy("other");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("other")).await);
    m.a.clip.copy("twice");
    assert!(eventually(WAIT, || m.b.clip.writes().len() == 3).await);
}

#[tokio::test]
async fn echo_a_to_b_to_a_does_not_bounce() {
    need_sftp_server!();
    let m = approved_mesh().await;
    m.a.engine().clip_auto(true).await.unwrap();
    m.b.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("ping-pong");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("ping-pong")).await);
    settle(10).await;
    // b received it and did not send it anywhere; a got nothing back.
    assert_eq!(m.b.engine().clip_status().sent, 0);
    assert_eq!(m.a.engine().clip_status().received, 0);
    assert!(m.a.clip.writes().is_empty());
    assert_eq!(m.a.ssh.recorded().connections, 0);
    // b's own next copy does go to a: the guard only stops echoes.
    m.b.clip.copy("pong");
    assert!(eventually(WAIT, || m.a.clip.text().as_deref() == Some("pong")).await);
    settle(10).await;
    assert_eq!(m.b.clip.writes(), vec!["ping-pong".to_owned()]);
}

#[tokio::test]
async fn three_rapid_copies_last_one_wins() {
    need_sftp_server!();
    // Copies two polls apart: each one is seen, and only the debounce keeps
    // the first two from going out.
    let a = NodeOpts {
        debounce: Duration::from_millis(800),
        ..NodeOpts::new(Duration::from_secs(10))
    };
    let m = approve_both(mesh_with(a, NodeOpts::new(Duration::from_secs(10))).await).await;
    m.a.engine().clip_auto(true).await.unwrap();
    for t in ["one", "two", "three"] {
        m.a.clip.copy(t);
        tokio::time::sleep(POLL * 2).await;
    }
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("three")).await);
    settle(10).await;
    // Only the last copy was ever written there.
    assert_eq!(m.b.clip.writes(), vec!["three".to_owned()]);
    assert_eq!(m.a.engine().clip_status().sent, 1);
}

#[tokio::test]
async fn copies_made_during_a_send_wait_and_only_the_newest_follows() {
    need_sftp_server!();
    let m = approved_mesh().await;
    m.a.engine().clip_auto(true).await.unwrap();
    // b is slow to set its clipboard: a's push of "one" stays in flight.
    // (Released on panic too: a blocked write would hang the runtime's shutdown.)
    struct Release(MemoryClipboard);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.block_writes(false);
        }
    }
    let _release = Release(m.b.clip.clone());
    m.b.clip.block_writes(true);
    m.a.clip.copy("one");
    assert!(eventually(WAIT, || m.b.clip.blocked_writes() == 1).await);
    m.a.clip.copy("two");
    settle(3).await;
    m.a.clip.copy("three");
    settle(3).await;
    assert_eq!(m.b.clip.blocked_writes(), 1, "one push at a time per peer");
    m.b.clip.block_writes(false);
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("three")).await);
    settle(6).await;
    assert_eq!(
        m.b.clip.writes(),
        vec!["one".to_owned(), "three".to_owned()]
    );
    assert_eq!(m.a.engine().clip_status().sent, 2);
}

#[tokio::test]
async fn copy_queued_before_auto_off_is_not_sent_after_auto_on() {
    need_sftp_server!();
    let m = approved_mesh().await;
    m.a.engine().clip_auto(true).await.unwrap();
    struct Release(MemoryClipboard);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.block_writes(false);
        }
    }
    let _release = Release(m.b.clip.clone());
    // "in flight" is being pushed (b is slow); "queued" waits in b's slot.
    m.b.clip.block_writes(true);
    m.a.clip.copy("in flight");
    assert!(eventually(WAIT, || m.b.clip.blocked_writes() == 1).await);
    m.a.clip.copy("queued");
    settle(3).await;
    // Off, then on again, before b finishes.
    m.a.engine().clip_auto(false).await.unwrap();
    m.a.engine().clip_auto(true).await.unwrap();
    m.b.clip.block_writes(false);
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("in flight")).await);
    settle(8).await;
    assert_eq!(m.b.clip.writes(), vec!["in flight".to_owned()]);
    // A copy made after auto mode came back on is sent.
    m.a.clip.copy("after");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("after")).await);
    assert_eq!(
        m.b.clip.writes(),
        vec!["in flight".to_owned(), "after".to_owned()]
    );
}

#[tokio::test]
async fn auto_off_watcher_sends_nothing() {
    need_sftp_server!();
    let m = approved_mesh().await;
    assert!(!m.a.engine().clip_status().auto, "off by default");
    m.a.clip.copy("stays here");
    settle(8).await;
    assert!(m.b.clip.writes().is_empty());
    assert_eq!(m.b.ssh.recorded().connections, 0);
    // With auto off, the clipboard is not even read.
    assert_eq!(m.a.clip.reads(), 0);

    // On, then off again: a copy made while off stays here.
    m.a.engine().clip_auto(true).await.unwrap();
    m.a.clip.copy("sent");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("sent")).await);
    m.a.engine().clip_auto(false).await.unwrap();
    m.a.clip.copy("not sent");
    settle(8).await;
    assert_eq!(m.b.clip.writes(), vec!["sent".to_owned()]);
}

#[tokio::test]
async fn auto_mode_persists_across_engine_restarts() {
    let eng = TestEngine::start("a").await.unwrap();
    assert!(!eng.engine().clip_status().auto);
    eng.engine().clip_auto(true).await.unwrap();
    let home = eng.stop().await;
    let mode = std::fs::metadata(home.paths().clip_settings()).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777,
        0o600
    );
    let eng = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    assert!(eng.engine().clip_status().auto);
    eng.engine().clip_auto(false).await.unwrap();
    let home = eng.stop().await;
    let eng = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    assert!(!eng.engine().clip_status().auto);
}

#[tokio::test]
async fn engine_start_with_auto_saved_on_does_not_send_what_is_already_copied() {
    need_sftp_server!();
    let mut m = approved_mesh().await;
    m.a.clip.copy("copied before the engine started");
    // `nestwork clip auto on` while the engine is stopped, then it starts.
    m.a.restart(|home| ClipSettings { auto: true }.save(home.paths()).unwrap())
        .await;
    assert!(m.a.engine().clip_status().auto);
    let reads = m.a.clip.reads();
    settle(8).await;
    assert!(m.a.clip.reads() > reads, "the watcher is running");
    assert!(m.b.clip.writes().is_empty());
    assert_eq!(m.b.ssh.recorded().connections, 0);
    // A copy made after the start is sent.
    m.a.clip.copy("copied after");
    assert!(eventually(WAIT, || m.b.clip.text().as_deref() == Some("copied after")).await);
    assert_eq!(m.b.clip.writes(), vec!["copied after".to_owned()]);
}

#[tokio::test]
async fn unreadable_clip_settings_keep_auto_mode_off() {
    let eng = TestEngine::start("a").await.unwrap();
    eng.engine().clip_auto(true).await.unwrap();
    let home = eng.stop().await;
    let path = home.paths().clip_settings();
    std::fs::write(&path, "auto = \"yes, please\"\n").unwrap();
    let eng = TestEngine::start_with(home, "a", |_| {}).await.unwrap();
    assert!(!eng.engine().clip_status().auto, "fail closed");
    // Turning it on again rewrites the file.
    eng.engine().clip_auto(true).await.unwrap();
    let home = eng.stop().await;
    assert!(ClipSettings::load(home.paths()).unwrap().auto);
}

#[tokio::test]
async fn unchanged_clipboard_is_not_read_again() {
    need_sftp_server!();
    let n = start_node(A, &[A], Duration::from_secs(5)).await;
    n.clip.copy("sits there");
    n.engine().clip_auto(true).await.unwrap();
    settle(3).await;
    let reads = n.clip.reads();
    settle(6).await;
    assert_eq!(n.clip.reads(), reads, "change marker unchanged: no read");
    n.clip.copy("new");
    assert!(eventually(WAIT, || n.clip.reads() > reads).await);

    // Without a change marker (Linux), every poll reads.
    let opts = NodeOpts {
        clip: MemoryClipboard::new().without_change_marker(),
        ..NodeOpts::new(Duration::from_secs(5))
    };
    let n = start_node_with(A, &[A], opts).await;
    n.clip.copy("sits there");
    n.engine().clip_auto(true).await.unwrap();
    settle(3).await;
    let reads = n.clip.reads();
    settle(3).await;
    assert!(n.clip.reads() > reads);
}

// ---------------------------------------------------------------------------
// Offline peers
// ---------------------------------------------------------------------------

/// A TCP port that accepts connections and never answers (a hung host).
async fn hung_tcp() -> (u16, tokio::task::JoinHandle<()>) {
    let l = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            held.push(s);
        }
    });
    (port, task)
}

#[tokio::test]
async fn offline_peer_times_out_and_others_still_get_it() {
    need_sftp_server!();
    let all = [A, B, DEAD];
    let deadline = Duration::from_secs(3);
    let a = start_node(A, &all, deadline).await;
    let b = start_node(B, &all, deadline).await;
    let (dead_port, _hung) = hung_tcp().await;
    write_ports(&a, &[(B, b.ssh.port()), (DEAD, dead_port)]);
    write_ports(&b, &[(A, a.ssh.port())]);
    approve_key(&a, b.key(), B).await;
    approve_key(&b, a.key(), A).await;
    // "dead" was approved earlier (its engine key is not reachable now).
    approve_key(&a, Identity::generate().unwrap().public_key(), DEAD).await;

    // Manual push: fails within its deadline.
    a.clip.copy("to the dead");
    let started = Instant::now();
    let err = a.engine().clip_push("dead").await.unwrap_err();
    let took = started.elapsed();
    assert!(matches!(err, NestError::Timeout { .. }), "{err}");
    assert!(took >= Duration::from_secs(2), "{took:?}");
    assert!(took < deadline + Duration::from_secs(5), "{took:?}");

    // Auto: b gets it while the dead peer is still timing out.
    a.engine().clip_auto(true).await.unwrap();
    let copied = Instant::now();
    a.clip.copy("for everyone");
    assert!(eventually(WAIT, || b.clip.text().as_deref() == Some("for everyone")).await);
    assert_eq!(
        a.engine().clip_status().last_error,
        None,
        "b got it only after the dead peer failed"
    );
    assert!(
        eventually(WAIT, || a.engine().clip_status().last_error.is_some()).await,
        "the dead peer never failed"
    );
    let err = a.engine().clip_status().last_error.unwrap();
    assert!(err.contains("dead") && err.contains("timed out"), "{err}");
    assert!(copied.elapsed() < deadline + Duration::from_secs(10));
    assert_eq!(a.engine().clip_status().sent, 1);
    drop(b);
}

// ---------------------------------------------------------------------------
// The dial helper
// ---------------------------------------------------------------------------

fn machine(endpoint_id: &str, name: &str) -> Machine {
    Machine {
        endpoint_id: endpoint_id.into(),
        short_id: endpoint_id.chars().take(10).collect(),
        hostname: Some(name.into()),
        networks: vec![MachineNetwork {
            name: "home".into(),
            ipv6: Ipv6Addr::LOCALHOST,
            is_coordinator: false,
        }],
        state: Online::Online,
        conn: None,
        rtt_ms: None,
        is_coordinator: false,
        own_device: false,
        incompatible: false,
        user_identity: None,
    }
}

/// A dialing side with no engine: identity, approvals, config in a temp home.
struct DialSide {
    home: TempHome,
    dialer: Dialer,
    local: LocalInfo,
}

fn dial_side(opts: DialOptions) -> DialSide {
    let home = TempHome::new().unwrap();
    std::fs::create_dir(home.paths().home()).unwrap();
    std::fs::set_permissions(
        home.paths().home(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let identity = Arc::new(Identity::load_or_create(home.paths()).unwrap());
    let store = nest_core::approvals::ApprovalStore::new(home.paths());
    let dialer = Dialer::new(
        home.paths().clone(),
        RayClient::new(home.root().join("no-rayfish.sock")),
        identity,
        store,
        opts,
    );
    DialSide {
        home,
        dialer,
        local: LocalInfo {
            name: "dialer".into(),
            endpoint_id: "ep-dialer".into(),
        },
    }
}

fn set_port(side: &DialSide, endpoint_id: &str, port: u16) {
    std::fs::write(
        side.home.paths().config_file(),
        format!("[ssh.ports]\n{endpoint_id:?} = {port}\n"),
    )
    .unwrap();
}

/// A remote "home" whose `.nestwork/run/link.sock` is served by `serve`.
fn remote_home() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new().prefix("rh").tempdir().unwrap();
    let run = dir.path().join(".nestwork/run");
    std::fs::create_dir_all(&run).unwrap();
    let sock = run.join("link.sock");
    (dir, sock)
}

#[tokio::test]
async fn dial_learns_the_remote_home_once_per_peer() {
    need_sftp_server!();
    // A real engine behind the SSH server, approved for the dialer.
    let m = mesh().await;
    let side = dial_side(dial_options(Duration::from_secs(10)));
    let ep = endpoint_hex(B.seed);
    set_port(&side, &ep, m.b.ssh.port());
    let claim_key = Identity::load(side.home.paths()).unwrap().public_key();
    approve_key(&m.b, claim_key, A).await;
    let target = machine(&ep, "b");

    for _ in 0..3 {
        let mut link = side.dialer.dial(&target, &side.local).await.unwrap();
        link.ping().await.unwrap();
        link.close().await;
    }
    let rec = m.b.ssh.recorded();
    assert_eq!(rec.subsystems, vec!["sftp".to_owned()], "{rec:?}");
    assert_eq!(rec.direct_streamlocal.len(), 3);
    let home = side.dialer.cached_home(&ep, USER).unwrap();
    assert_eq!(
        rec.direct_streamlocal[0],
        format!("{home}/.nestwork/run/link.sock")
    );
}

#[tokio::test]
async fn dial_without_an_engine_says_so_and_forgets_the_home() {
    need_sftp_server!();
    let (dir, _sock) = remote_home();
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(dir.path())
        .start()
        .await
        .unwrap();
    let side = dial_side(dial_options(Duration::from_secs(20)));
    set_port(&side, "ep-none", srv.port());
    let err = side
        .dialer
        .dial(&machine("ep-none", "none"), &side.local)
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("no Nestwork engine answers on \"none\""),
        "{msg}"
    );
    assert!(msg.contains("`nestwork daemon`"), "{msg}");
    // Asked again next time (the home may have moved).
    assert!(side.dialer.cached_home("ep-none", USER).is_none());
}

#[tokio::test]
async fn dial_streamlocal_open_has_a_deadline() {
    need_sftp_server!();
    let (dir, sock) = remote_home();
    let (_p, _task) = listen_and_hang(&sock);
    // Two servers with the same host key (one machine whose port changed):
    // the first teaches the home, the second never confirms a channel open.
    let good = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(dir.path())
        .host_key_seed([9; 32])
        .start()
        .await
        .unwrap();
    let stalled = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(dir.path())
        .host_key_seed([9; 32])
        .never_confirm_channel_opens()
        .start()
        .await
        .unwrap();
    let mut opts = dial_options(Duration::from_secs(20));
    opts.ssh.op_timeout = Duration::from_secs(1);
    opts.link.handshake_timeout = Duration::from_millis(300);
    let side = dial_side(opts);
    let target = machine("ep-stall", "stall");

    set_port(&side, "ep-stall", good.port());
    let err = side.dialer.dial(&target, &side.local).await.unwrap_err();
    assert!(
        matches!(&err, NestError::Timeout { op, .. } if op.starts_with("link")),
        "{err}"
    );
    assert!(side.dialer.cached_home("ep-stall", USER).is_some());

    set_port(&side, "ep-stall", stalled.port());
    let started = Instant::now();
    let err = side.dialer.dial(&target, &side.local).await.unwrap_err();
    let took = started.elapsed();
    assert!(
        matches!(&err, NestError::Timeout { after, .. } if *after == Duration::from_secs(1)),
        "{err}"
    );
    assert!(took >= Duration::from_millis(900), "{took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
    // The cached home was used: no SFTP on the stalled server, one open tried.
    let rec = stalled.recorded();
    assert!(rec.subsystems.is_empty(), "{rec:?}");
    assert_eq!(rec.channel_opens, 1, "{rec:?}");
}

/// A link socket that accepts and never speaks (a hung engine).
fn listen_and_hang(path: &std::path::Path) -> (PathBuf, tokio::task::JoinHandle<()>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let l = UnixListener::bind(path).unwrap();
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            held.push(s);
        }
    });
    (path.to_owned(), task)
}

#[tokio::test]
async fn dial_to_a_hung_engine_times_out() {
    need_sftp_server!();
    let (dir, sock) = remote_home();
    let (_p, _task) = listen_and_hang(&sock);
    let srv = TestSshServer::builder()
        .allow_user(USER)
        .home_dir(dir.path())
        .start()
        .await
        .unwrap();
    let mut opts = dial_options(Duration::from_secs(20));
    opts.link.handshake_timeout = Duration::from_millis(800);
    let side = dial_side(opts);
    set_port(&side, "ep-hung", srv.port());
    let started = Instant::now();
    let err = side
        .dialer
        .dial(&machine("ep-hung", "hung"), &side.local)
        .await
        .unwrap_err();
    let took = started.elapsed();
    // The handshake deadline (its first read is bounded by it too).
    assert!(
        matches!(&err, NestError::Timeout { op, after }
            if op.starts_with("link") && *after == Duration::from_millis(800)),
        "{err}"
    );
    assert!(took >= Duration::from_millis(700), "{took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");

    // The outer deadline holds even when every step has a longer one.
    let mut opts = dial_options(Duration::from_millis(600));
    opts.link.handshake_timeout = Duration::from_secs(30);
    let side = dial_side(opts);
    set_port(&side, "ep-hung", srv.port());
    let started = Instant::now();
    let err = side
        .dialer
        .dial(&machine("ep-hung", "hung"), &side.local)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NestError::Timeout { after, .. } if *after == Duration::from_millis(600)),
        "{err}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}
