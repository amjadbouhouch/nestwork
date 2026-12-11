//! Fake Rayfish daemon for tests: a Unix socket in its own temp dir that
//! speaks the real `ray_proto` wire format (4-byte length + msgpack named map,
//! 1 MiB cap) and answers from a script.
//!
//! ```no_run
//! use std::time::Duration;
//! use nest_testkit::fake_ray::{FakeRay, FakeStatus, Kind, Reply, network, peer};
//! use ray_proto::ipc::{NetworkRole, PeerState};
//!
//! let ray = FakeRay::start();
//! let status = FakeStatus::new(1).network(network(
//!     "home",
//!     NetworkRole::Member,
//!     vec![peer(2, Some("desktop"), PeerState::Active)],
//! ));
//! ray.on(Kind::status(), Reply::status(status));        // every Status; also the roster
//! ray.once(Kind::ping(), Reply::ping("desktop", "home", vec![Some(9.0)])); // next Ping only
//! ray.on(Kind::of(&ray_proto::ipc::IpcMessage::Netcheck), Reply::hang().delay(Duration::from_secs(1)));
//! // ... point the code under test at ray.socket() ...
//! let sent = ray.take_requests(); // every decoded request, in arrival order
//! ```
//!
//! The daemon runs on its own thread and runtime, so it works from sync and
//! async tests alike. Dropping it stops the thread and deletes the socket.
//! Requests with no script get `Error{"fake ray: no reply scripted for X"}`.
//!
//! **Peer names are checked like Rayfish checks them.** For a request that
//! names a peer (by default `Ping`; add more with [`FakeRay::check_peer`]),
//! the fake resolves the name against the roster of the last scripted
//! [`Reply::status`] (or [`FakeRay::set_roster`]) using the same rule as the
//! daemon ([`Resolver`]). A name Rayfish could not resolve gets
//! `Error{"unknown peer '<x>'"}` before any scripted reply, so a client that
//! sends e.g. a mesh IPv6 in `Ping.peer` fails here as it would for real.
//!
//! **Change requests are checked like Rayfish checks them (slice S2).** In
//! Rayfish's order: the caller check ([`FakeRay::set_auth`]: open reads always
//! pass, anything else gets Rayfish's exact permission-denied text when the
//! caller is not the operator); then each handler's own checks for
//! `InviteCreate/List/Revoke`, `Requests`, `Accept/DenyRequest`, `Kick`,
//! `FirewallSshAllow`, `FirewallAdd/Remove` and `Join` (network exists, coordinator role, peer
//! resolved within the network by [`FakeStatus::resolve_in_network`],
//! `reusable` + `hostname`, …); then a scripted reply if there is one; else
//! the fake acts on its own state (invite ledger, pending requests, SSH
//! grants, firewall rules) the way Rayfish does, e.g. a repeated `InviteRevoke` answers `Ok`
//! again. Each rule cites its Rayfish source line.
//!
//! **`Create`, `Up`, `Down` (slice S-M1)** follow the same order: the
//! Rayfish.app refusal of `Up`/`Down` ([`FakeRay::set_app_mode`]), name and
//! hostname rules, name already in use (roster networks, inactive networks,
//! networks created here); then the fake creates the network or flips its
//! data plane ([`FakeRay::set_active`]) and answers with Rayfish's texts.
//!
//! **`SetHostname` (slice R-1)**: the caller check, then Rayfish's name rule
//! and network lookup; a coordinator gets a clash suffix (`-1`) against the
//! other members' names, a member the name as asked; the applied names are
//! kept ([`FakeRay::hostnames_set`]); [`FakeRay::fail_hostname_save`] makes
//! one network fail like a config that cannot be saved.
//!
//! **`AdminAdd`, `AdminCancel`, `AdminList` (slice C-1)**: the caller
//! check (none is an open read), then Rayfish's handlers: network active,
//! this node holds the key, the target resolved like `resolve_admin_target`;
//! a grant to an `Active` member is delivered at once, any other queued
//! until [`FakeRay::admins`] says otherwise; cancel drops a queued one;
//! list gives this node, the granted and the queued.
//!
//! **Transport.** Unix: a Unix socket in its own temp dir. Windows (X-W2):
//! a named pipe on a fresh random name (`\\.\pipe\nestwork-fake-ray-…`),
//! served like Rayfish serves `\\.\pipe\rayfish`: the first instance is
//! created with `first_pipe_instance` (a name already taken fails the fake's
//! start instead of sharing it; rf:src/daemon/mesh/bootstrap.rs:1700-1703),
//! and a new instance is made after each connection
//! (rf:src/daemon/mesh/bootstrap.rs:1632-1657). [`FakeRay::socket`] returns
//! the pipe name; `nest_core` opens it only in builds with its
//! `test-boundary` feature. The texts Rayfish words per OS (the operator
//! refusal, [`NOT_OPERATOR_MESSAGE`]) follow the OS the fake runs on.

use std::collections::{HashMap, VecDeque};
use std::mem::Discriminant;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use ray_proto::GroupMode;
use ray_proto::ipc::{
    self, ConnType, ConnectionInfo, ConnectionQuality, FirewallRuleView, InactiveNetwork,
    InviteInfo, IpcMessage, KickTarget, MeshVersionMismatch, NetworkRole, NetworkStatus,
    NodeStatus, PeerState, PeerStatus, PendingRequestInfo, SshAllowView,
};
/// The field types of [`FakeRule`], for crates that seed rules without
/// depending on ray-proto.
pub use ray_proto::{Action as FwAction, Direction, Protocol};
#[cfg(unix)]
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// The `ray_proto` types tests usually need, so test crates (e.g. nest-cli)
/// need no `ray-proto` dependency of their own.
pub use ray_proto::ipc::{
    ConnType as RayConnType, IpcMessage as RayMessage, NetworkRole as RayRole,
    NetworkStatus as RayNetwork, PeerState as RayPeerState, PeerStatus as RayPeer,
};
use tokio::sync::oneshot;

/// File sharing (F-1): `ListFiles`, sends, accept, reject.
mod files;

/// Co-coordinator grants (C-1): `AdminAdd`, `AdminCancel`, `AdminList`.
mod admin;
pub use admin::FakeAdmins;

/// `ray_proto`'s framed connection over `S`.
mod tokio_util_framed {
    pub type Framed<S> =
        tokio_util::codec::Framed<S, ray_proto::ipc::MsgpackCodec<ray_proto::ipc::IpcMessage>>;
}
pub use files::{FakeAccept, FakeIncoming, FakeSent, INTERNAL_FILE_FRAME};

/// Which request a script entry answers: an `IpcMessage` variant, matched by
/// `std::mem::discriminant`, so a typo cannot compile.
///
/// `Kind::of(&IpcMessage::Netcheck)` for any variant; field values of the
/// sample do not matter.
#[derive(Debug, Clone)]
pub struct Kind {
    disc: Discriminant<IpcMessage>,
    name: String,
}

impl Kind {
    /// The kind of `sample`'s variant.
    pub fn of(sample: &IpcMessage) -> Self {
        Self {
            disc: std::mem::discriminant(sample),
            name: kind_name(sample),
        }
    }

    pub fn status() -> Self {
        Self::of(&IpcMessage::Status)
    }

    pub fn ping() -> Self {
        Self::of(&IpcMessage::Ping {
            peer: String::new(),
            count: 0,
            interval_ms: 0,
        })
    }

    /// Variant name, e.g. `"Ping"`.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl PartialEq for Kind {
    fn eq(&self, other: &Self) -> bool {
        self.disc == other.disc
    }
}

impl Eq for Kind {}

/// How Rayfish v0.5.21 resolves the `peer` field of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolver {
    /// `resolve_peer_name` (used by `Ping`): a Magic DNS name (`<host>`,
    /// `<host>.ray`, `<host>.<network>[.ray]`; exact, case-sensitive, valid
    /// hostnames only), `self`, or an endpoint-id prefix that names exactly
    /// one peer. **No IPv6 addresses.** See [`FakeStatus::resolve_peer`].
    Name,
    /// `resolve_peer_flexible` (firewall `--peer`): everything `Name` takes,
    /// plus a mesh IPv6 or a full device or user identity of a roster peer.
    /// See [`FakeStatus::resolve_flexible`].
    Flexible,
}

/// Pulls the peer name out of a request, if the request carries one.
pub type PeerField = fn(&IpcMessage) -> Option<&str>;

fn ping_peer(msg: &IpcMessage) -> Option<&str> {
    match msg {
        IpcMessage::Ping { peer, .. } => Some(peer),
        _ => None,
    }
}

/// The `IpcMessage` variant name of a request (`"Status"`, `"Ping"`, …).
pub fn kind_name(msg: &IpcMessage) -> String {
    // The derived Debug output starts with the variant name.
    format!("{msg:?}")
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect()
}

type MakeReply = Arc<dyn Fn() -> IpcMessage + Send + Sync>;

#[derive(Clone)]
enum Action {
    /// Send this message as a normal frame.
    Send(MakeReply),
    /// Close the connection without replying.
    Close,
    /// A correctly framed body that is not msgpack.
    Garbage,
    /// A length prefix over 1 MiB, then some bytes, then close.
    Oversize,
    /// Read the request, then never answer (until the fake stops).
    Hang,
}

/// One scripted answer: what to do, after an optional delay.
#[derive(Clone)]
pub struct Reply {
    action: Action,
    delay: Duration,
    /// F-3: the delay ends early once this gives a time that has passed (a
    /// canceled receive answers its accept when its task ends).
    ends: Option<Ends>,
    /// Set by [`Reply::status`]: becomes the roster peer names resolve against.
    roster: Option<FakeStatus>,
}

type Ends = Arc<dyn Fn() -> Option<std::time::Instant> + Send + Sync>;

impl Reply {
    /// Reply with whatever `make` builds (called once per request, since
    /// `IpcMessage` is not `Clone`).
    pub fn with(make: impl Fn() -> IpcMessage + Send + Sync + 'static) -> Self {
        Self::new(Action::Send(Arc::new(make)))
    }

    /// `StatusResponse` built from `status` on every request.
    /// Registering it with `on`/`once` also sets the fake's roster.
    pub fn status(status: FakeStatus) -> Self {
        let roster = status.clone();
        let mut reply = Self::with(move || IpcMessage::StatusResponse(status.build()));
        reply.roster = Some(roster);
        reply
    }

    /// `Error { message }`, e.g. `"permission denied: …"`.
    pub fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self::with(move || IpcMessage::Error {
            message: message.clone(),
        })
    }

    /// `Ok { message }`.
    pub fn ok(message: impl Into<String>) -> Self {
        let message = message.into();
        Self::with(move || IpcMessage::Ok {
            message: message.clone(),
        })
    }

    /// `PingResponse` with these per-probe RTTs (`None` = lost).
    pub fn ping(
        peer_name: impl Into<String>,
        network: impl Into<String>,
        probes: Vec<Option<f64>>,
    ) -> Self {
        let (peer_name, network) = (peer_name.into(), network.into());
        Self::with(move || IpcMessage::PingResponse {
            peer_name: peer_name.clone(),
            conn_type: ConnType::Direct,
            remote_addr: None,
            network: network.clone(),
            probes: probes.clone(),
            probe_details: Vec::new(),
        })
    }

    pub fn close() -> Self {
        Self::new(Action::Close)
    }

    pub fn garbage() -> Self {
        Self::new(Action::Garbage)
    }

    pub fn oversize() -> Self {
        Self::new(Action::Oversize)
    }

    pub fn hang() -> Self {
        Self::new(Action::Hang)
    }

    /// Wait this long (after reading the request) before acting.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// F-3: end the delay early once `ends` gives a time that has passed.
    pub(crate) fn ends_early(
        mut self,
        ends: impl Fn() -> Option<std::time::Instant> + Send + Sync + 'static,
    ) -> Self {
        self.ends = Some(Arc::new(ends));
        self
    }

    fn new(action: Action) -> Self {
        Self {
            action,
            delay: Duration::ZERO,
            ends: None,
            roster: None,
        }
    }
}

type Disc = Discriminant<IpcMessage>;

struct Script {
    sticky: HashMap<Disc, Reply>,
    queued: HashMap<Disc, VecDeque<Reply>>,
    roster: Option<FakeStatus>,
    peer_checks: HashMap<Disc, (Resolver, PeerField)>,
    /// Network state the S2 mutations act on (see [`FakeState`]).
    state: FakeState,
}

impl Default for Script {
    fn default() -> Self {
        let mut peer_checks = HashMap::new();
        peer_checks.insert(Kind::ping().disc, (Resolver::Name, ping_peer as PeerField));
        Self {
            sticky: HashMap::new(),
            queued: HashMap::new(),
            roster: None,
            peer_checks,
            state: FakeState::default(),
        }
    }
}

impl Script {
    fn next(&mut self, kind: &Disc) -> Option<Reply> {
        if let Some(r) = self.queued.get_mut(kind).and_then(VecDeque::pop_front) {
            return Some(r);
        }
        self.sticky.get(kind).cloned()
    }

    /// `Some(error reply)` when the request names a peer Rayfish would not find.
    fn reject_peer(&self, request: &IpcMessage) -> Option<Reply> {
        let (resolver, field) = self.peer_checks.get(&std::mem::discriminant(request))?;
        let name = field(request)?;
        let found = self
            .roster
            .as_ref()
            .and_then(|r| r.resolve_peer(*resolver, name));
        match found {
            Some(_) => None,
            None => Some(Reply::error(format!("unknown peer '{name}'"))),
        }
    }

    fn remember_roster(&mut self, reply: &Reply) {
        if let Some(r) = &reply.roster {
            self.roster = Some(r.clone());
        }
    }
}

#[derive(Default)]
struct Shared {
    script: Mutex<Script>,
    requests: Mutex<Vec<IpcMessage>>,
    connections: AtomicUsize,
}

/// A running fake daemon. See the module docs.
pub struct FakeRay {
    #[cfg(unix)]
    _dir: TempDir,
    socket: PathBuf,
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// How long the fake waits for a request after a client connects.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

impl FakeRay {
    /// Bind a socket in a fresh temp dir (Unix) or a pipe on a fresh name
    /// (Windows) and start serving. Panics on setup failure (test helper).
    pub fn start() -> Self {
        #[cfg(unix)]
        let (dir, socket, listener) = {
            // Short prefix: Unix socket paths are limited to ~104 bytes on macOS.
            let dir = tempfile::Builder::new()
                .prefix("nwray")
                .tempdir()
                .expect("temp dir");
            let socket = dir.path().join("ray.sock");
            let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind fake ray");
            listener.set_nonblocking(true).expect("nonblocking");
            (dir, socket, listener)
        };
        #[cfg(windows)]
        let (socket, listener) = {
            let name = unique_pipe_name("ray");
            (PathBuf::from(&name), name)
        };

        let shared = Arc::new(Shared::default());
        let (stop, stopped) = oneshot::channel();
        let (ready, is_ready) = std::sync::mpsc::channel();
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("fake-ray".into())
                .spawn(move || serve(listener, shared, stopped, ready))
                .expect("spawn fake ray")
        };
        // The pipe exists only once its first instance is created, on the
        // fake's runtime; a client started before that would see "missing".
        is_ready
            .recv()
            .expect("fake ray thread")
            .expect("listen fake ray");
        Self {
            #[cfg(unix)]
            _dir: dir,
            socket,
            shared,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// Path (Unix) or pipe name (Windows) to point `NEST_RAY_SOCKET` /
    /// `RayClient::new` at.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Answer every request of `kind` with `reply` (replaces an earlier `on`).
    pub fn on(&self, kind: Kind, reply: Reply) -> &Self {
        let mut script = self.shared.script.lock().unwrap();
        script.remember_roster(&reply);
        script.sticky.insert(kind.disc, reply);
        drop(script);
        self
    }

    /// Answer the next request of `kind` with `reply`, once. Queued replies
    /// are used in order before falling back to `on`.
    pub fn once(&self, kind: Kind, reply: Reply) -> &Self {
        let mut script = self.shared.script.lock().unwrap();
        script.remember_roster(&reply);
        script.queued.entry(kind.disc).or_default().push_back(reply);
        drop(script);
        self
    }

    /// Roster that peer names resolve against (set implicitly by
    /// [`Reply::status`]).
    pub fn set_roster(&self, roster: FakeStatus) -> &Self {
        self.shared.script.lock().unwrap().roster = Some(roster);
        self
    }

    /// Check the peer named by requests of `kind` the way Rayfish does
    /// (`resolver`) and reply `Error{"unknown peer '<x>'"}` if it would not
    /// resolve. `field` extracts the name, e.g.
    /// `|m| match m { IpcMessage::Kick { peer, .. } => Some(peer), _ => None }`.
    /// `Ping` is checked by default.
    pub fn check_peer(&self, kind: Kind, resolver: Resolver, field: PeerField) -> &Self {
        self.shared
            .script
            .lock()
            .unwrap()
            .peer_checks
            .insert(kind.disc, (resolver, field));
        self
    }

    /// How the fake treats the caller for change requests (default
    /// [`Auth::Operator`]). Open reads always pass, like Rayfish.
    pub fn set_auth(&self, auth: Auth) -> &Self {
        self.shared.script.lock().unwrap().state.auth = auth;
        self
    }

    /// S-M1: answer like the macOS Rayfish.app packet tunnel, which refuses
    /// `Up`/`Down`/`Shutdown` after the caller check
    /// (rf:src/daemon/mesh/bootstrap.rs:1576-1586). Combine with
    /// [`Auth::AppOtherUser`] for a caller who is not the app's user.
    pub fn set_app_mode(&self, on: bool) -> &Self {
        self.shared.script.lock().unwrap().state.node.app_mode = on;
        self
    }

    /// S-M1: whether the fake's data plane is up (`Up`/`Down` flip it;
    /// default up, like [`FakeStatus::new`]). Independent of the `active`
    /// field of scripted `Status` replies.
    pub fn set_active(&self, active: bool) -> &Self {
        self.shared.script.lock().unwrap().state.node.active = active;
        self
    }

    /// S-M1: see [`FakeRay::set_active`].
    pub fn is_active(&self) -> bool {
        self.shared.script.lock().unwrap().state.node.active
    }

    /// S-M1: names of the networks `Create` made, in order.
    pub fn created_networks(&self) -> Vec<String> {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .node
            .created
            .clone()
    }

    /// R-1: every name `SetHostname` applied, as (network, name), oldest
    /// first. Scripted `Status` replies do not change: script the renamed
    /// roster when a test reads it again.
    pub fn hostnames_set(&self) -> Vec<(String, String)> {
        self.shared.script.lock().unwrap().state.hostnames.clone()
    }

    /// R-1: `SetHostname` on `network` fails as when Rayfish cannot save its
    /// config (rf:src/daemon/mod.rs:1219-1229): nothing changes, an error.
    pub fn fail_hostname_save(&self, network: &str) -> &Self {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .hostname_save_fails
            .push(network.to_owned());
        self
    }

    /// C-1: seed a grant of the key of `network` to the peer of `seed`, as
    /// delivered (`pending` false) or waiting for its device (true).
    pub fn add_admin_grant(&self, network: &str, seed: u8, pending: bool) -> &Self {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .admin
            .add(network, endpoint_hex(seed), pending);
        self
    }

    /// C-1: the grants of `network` now (full ids).
    pub fn admins(&self, network: &str) -> FakeAdmins {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .admin
            .networks
            .get(network)
            .cloned()
            .unwrap_or_default()
    }

    /// Put an invite in `network`'s ledger (what `InviteList` reports and
    /// `InviteRevoke` acts on).
    pub fn add_invite(&self, network: &str, invite: FakeInvite) -> &Self {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .invites
            .entry(network.to_owned())
            .or_default()
            .push(invite);
        self
    }

    /// The invite ledger of `network` now.
    pub fn invites(&self, network: &str) -> Vec<FakeInvite> {
        let script = self.shared.script.lock().unwrap();
        script
            .state
            .invites
            .get(network)
            .cloned()
            .unwrap_or_default()
    }

    /// Pending join requests on `network`: `(seed, claimed hostname)`.
    pub fn set_pending(&self, network: &str, pending: Vec<(u8, Option<&str>)>) -> &Self {
        let list = pending
            .into_iter()
            .map(|(seed, hostname)| FakePending {
                seed,
                hostname: hostname.map(str::to_owned),
                denied: false,
            })
            .collect();
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .pending
            .insert(network.to_owned(), list);
        self
    }

    /// Pending requests of `network` now (accepted ones are gone, denied
    /// ones are flagged).
    pub fn pending(&self, network: &str) -> Vec<FakePending> {
        let script = self.shared.script.lock().unwrap();
        script
            .state
            .pending
            .get(network)
            .cloned()
            .unwrap_or_default()
    }

    /// F-1: a file offered to this node by the peer of `from_seed`
    /// (waiting for accept or reject). Returns its id.
    pub fn add_incoming_file(&self, from_seed: u8, filename: &str, size: u64) -> u64 {
        let mut script = self.shared.script.lock().unwrap();
        let files = &mut script.state.files;
        files.next_id += 1;
        let id = files.next_id;
        files.pending.push(FakeIncoming {
            id,
            from_seed,
            filename: filename.to_owned(),
            size,
        });
        id
    }

    /// F-1: the offers still waiting.
    pub fn incoming_files(&self) -> Vec<FakeIncoming> {
        let mut script = self.shared.script.lock().unwrap();
        script.state.files.settle();
        script.state.files.pending.clone()
    }

    /// F-3: queue a canceled receive's offer again only `delay` after the
    /// cancel's answer (Rayfish's receive task ends after it answers).
    pub fn set_cancel_return_delay(&self, delay: Duration) -> &Self {
        self.shared.script.lock().unwrap().state.files.return_delay = delay;
        self
    }

    /// F-1: every file the fake took for sending, in order.
    pub fn files_sent(&self) -> Vec<FakeSent> {
        self.shared.script.lock().unwrap().state.files.sent.clone()
    }

    /// F-1: every accept the fake answered (id and the folder sent).
    pub fn file_accepts(&self) -> Vec<FakeAccept> {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .files
            .accepts
            .clone()
    }

    /// F-1: answer each accept only after `delay` (the offer leaves the
    /// waiting list at once, as Rayfish's receive task takes it).
    pub fn set_accept_delay(&self, delay: Duration) -> &Self {
        self.shared.script.lock().unwrap().state.files.accept_delay = delay;
        self
    }

    /// F-2: write each accepted file where the reply says it was saved
    /// (zeros, its size up to 1 MiB), creating the folder, as Rayfish does.
    pub fn set_accept_writes(&self, on: bool) -> &Self {
        self.shared.script.lock().unwrap().state.files.accept_writes = on;
        self
    }

    /// F-2: every `CancelTransfer` id the fake answered.
    pub fn file_cancels(&self) -> Vec<u64> {
        self.shared
            .script
            .lock()
            .unwrap()
            .state
            .files
            .cancels
            .clone()
    }

    /// F-2: a send from this node, as `ListFiles` would list it: `state`
    /// is "offered", "transferring", "done" or "failed". Returns its
    /// transfer id.
    pub fn add_outgoing_transfer(
        &self,
        to_seed: u8,
        filename: &str,
        size: u64,
        transferred: u64,
        state: &str,
    ) -> u64 {
        self.shared.script.lock().unwrap().state.files.add_outgoing(
            short_hex(to_seed),
            filename,
            size,
            transferred,
            state,
        )
    }

    /// Mesh SSH server state (default: off, port 22, no grants).
    pub fn set_ssh(&self, enabled: bool, port: u16) -> &Self {
        let mut script = self.shared.script.lock().unwrap();
        script.state.ssh.enabled = enabled;
        script.state.ssh.port = port;
        drop(script);
        self
    }

    /// Store a mesh SSH grant as Rayfish would hold it in its config: `peer`
    /// is the stored literal (a user identity hex, a device id or `*`).
    pub fn add_ssh_grant(&self, network: &str, peer: &str, users: Vec<String>) -> &Self {
        let mut script = self.shared.script.lock().unwrap();
        let nets = &mut script.state.ssh.networks;
        let idx = match nets.iter().position(|(n, _)| n == network) {
            Some(i) => i,
            None => {
                nets.push((network.to_owned(), Vec::new()));
                nets.len() - 1
            }
        };
        nets[idx].1.retain(|r| r.peer != peer);
        nets[idx].1.push(SshAllowView {
            peer: peer.to_owned(),
            users,
        });
        drop(script);
        self
    }

    /// Add the rule a network's firewall suggestion `tcp:<port>` for any peer
    /// becomes (rf:src/firewall.rs:1164-1173): inbound allow TCP `port`,
    /// scoped to `network`, origin `Network(network)`. Appended last, as
    /// `replace_network_rules` extends the list (rf:src/firewall.rs:330-334).
    pub fn add_suggested_rule(&self, network: &str, port: u16) -> &Self {
        let rule = FakeFwRule {
            direction: Direction::In,
            action: FwAction::Allow,
            protocol: Protocol::Tcp,
            port: Some((port, port)),
            peer: None,
            network: Some(network.to_owned()),
            origin: Some(network.to_owned()),
        };
        self.edit_rules(|rules| rules.push(rule))
    }

    /// Install the mesh SSH passthrough rule as `ray firewall ssh on` does
    /// (`set_ssh_passthrough`, rf:src/firewall.rs:873-891): any earlier `Ssh`
    /// rule is dropped and inbound allow TCP `port`, any peer, any network,
    /// origin `Ssh` goes **first** (rf:src/firewall.rs:884-888,
    /// `ssh_passthrough_rule` rf:src/firewall.rs:186-199).
    pub fn add_ssh_passthrough_rule(&self, port: u16) -> &Self {
        let rule = FakeFwRule {
            direction: Direction::In,
            action: FwAction::Allow,
            protocol: Protocol::Tcp,
            port: Some((port, port)),
            peer: None,
            network: None,
            origin: Some("ssh".to_owned()),
        };
        self.edit_rules(|rules| {
            rules.retain(|r| r.origin.as_deref() != Some("ssh"));
            rules.insert(0, rule);
        })
    }

    /// Add a locally made `deny in tcp <port>` (any peer) rule the way
    /// `FirewallAdd` installs one: same-selector rule dropped, new rule first
    /// (rf:src/daemon/mesh/firewall.rs:83-100).
    pub fn add_deny_rule(&self, port: u16, network: Option<&str>) -> &Self {
        let rule = FakeFwRule {
            direction: Direction::In,
            action: FwAction::Deny,
            protocol: Protocol::Tcp,
            port: Some((port, port)),
            peer: None,
            network: network.map(str::to_owned),
            origin: None,
        };
        self.edit_rules(|rules| {
            rules.retain(|r| !r.same_selector(&rule));
            rules.insert(0, rule);
        })
    }

    /// Seed one firewall rule of any shape, placed where Rayfish puts a rule
    /// of that origin:
    /// - [`FakeOrigin::Local`] as `FirewallAdd` installs it: a rule with the
    ///   same selector (direction, protocol, port, peer, network; not action
    ///   or origin) is dropped and the new rule goes first
    ///   (rf:src/daemon/mesh/firewall.rs:89-100, rf:src/firewall.rs:206-212).
    ///   A network the node is not on is kept, as Rayfish keeps it
    ///   (rf:src/daemon/mesh/firewall.rs:69-77): the "left network" case
    ///   (Rayfish keeps rules on leave, rf:src/daemon/network_registry.rs:958-970,
    ///   1048-1062).
    /// - [`FakeOrigin::Network`] as materialized suggestions are installed:
    ///   appended last (`replace_network_rules`, rf:src/firewall.rs:330-334).
    ///
    /// Panics on a rule Rayfish cannot hold (see [`FakeRule`]).
    pub fn add_rule(&self, rule: FakeRule) -> &Self {
        let rule = rule.checked();
        self.edit_rules(|rules| {
            if rule.origin.is_none() {
                rules.retain(|r| !r.same_selector(&rule));
                rules.insert(0, rule);
            } else {
                rules.push(rule);
            }
        })
    }

    /// Replace the whole rule list, in this order, as Rayfish loads
    /// `firewall.toml` at start: parsed as written, no same-selector merge
    /// (rf:src/firewall.rs:931-939, rf:src/daemon/mesh/bootstrap.rs:549-552).
    /// A hand-edited file can so hold rules `FirewallAdd` would have merged.
    /// Panics on a rule Rayfish cannot hold (see [`FakeRule`]).
    pub fn load_rules(&self, rules: Vec<FakeRule>) -> &Self {
        let rules: Vec<FakeFwRule> = rules.into_iter().map(FakeRule::checked).collect();
        self.edit_rules(|r| *r = rules)
    }

    /// `ray firewall default allow|deny` and `ray firewall off|on`: Rayfish
    /// sets these through its config, not an IPC firewall message
    /// (rf:src/cli/firewall.rs:372-387); `FirewallShow` reports them
    /// (rf:src/daemon/mesh/firewall.rs:131-140).
    pub fn set_firewall_defaults(&self, inbound_allow: bool, disabled: bool) -> &Self {
        let mut script = self.shared.script.lock().unwrap();
        script.state.firewall.default_inbound = if inbound_allow {
            FwAction::Allow
        } else {
            FwAction::Deny
        };
        script.state.firewall.disabled = disabled;
        drop(script);
        self
    }

    fn edit_rules(&self, edit: impl FnOnce(&mut Vec<FakeFwRule>)) -> &Self {
        let mut script = self.shared.script.lock().unwrap();
        edit(&mut script.state.firewall.rules);
        drop(script);
        self
    }

    /// The firewall rules now, as `FirewallShow` lists them.
    pub fn firewall_rules(&self) -> Vec<FirewallRuleView> {
        let script = self.shared.script.lock().unwrap();
        script
            .state
            .firewall
            .rules
            .iter()
            .map(FakeFwRule::view)
            .collect()
    }

    /// Mesh SSH grants now: `(network, [(peer, users)])`.
    pub fn ssh_grants(&self) -> Vec<(String, Vec<SshRule>)> {
        let script = self.shared.script.lock().unwrap();
        script
            .state
            .ssh
            .networks
            .iter()
            .map(|(n, rules)| {
                (
                    n.clone(),
                    rules
                        .iter()
                        .map(|r| (r.peer.clone(), r.users.clone()))
                        .collect(),
                )
            })
            .collect()
    }

    /// Every request decoded so far, oldest first; clears the list.
    pub fn take_requests(&self) -> Vec<IpcMessage> {
        std::mem::take(&mut *self.shared.requests.lock().unwrap())
    }

    /// Variant names of the requests decoded so far (does not clear).
    pub fn request_kinds(&self) -> Vec<String> {
        self.shared
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(kind_name)
            .collect()
    }

    /// Number of connections accepted so far.
    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::SeqCst)
    }
}

impl Drop for FakeRay {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What [`serve`] listens on: a bound Unix socket, or a pipe name.
#[cfg(unix)]
type Listen = std::os::unix::net::UnixListener;
#[cfg(windows)]
type Listen = String;

fn serve(
    listener: Listen,
    shared: Arc<Shared>,
    stopped: oneshot::Receiver<()>,
    ready: std::sync::mpsc::Sender<std::io::Result<()>>,
) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fake ray runtime");
    rt.block_on(accept_loop(listener, shared, stopped, ready));
    // Dropping the runtime cancels hung connection tasks.
    rt.shutdown_timeout(Duration::from_millis(100));
}

#[cfg(unix)]
async fn accept_loop(
    listener: Listen,
    shared: Arc<Shared>,
    mut stopped: oneshot::Receiver<()>,
    ready: std::sync::mpsc::Sender<std::io::Result<()>>,
) {
    let listener = match tokio::net::UnixListener::from_std(listener) {
        Ok(l) => l,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                shared.connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(handle(stream, shared.clone()));
            }
        }
    }
}

/// Rayfish's pipe loop (rf:src/daemon/mesh/bootstrap.rs:1611-1660): one
/// instance waits; once a client connects, a new instance is created and the
/// connected one is served. The first instance claims the name
/// (`first_pipe_instance`, rf:src/daemon/mesh/bootstrap.rs:1700-1703).
#[cfg(windows)]
async fn accept_loop(
    name: Listen,
    shared: Arc<Shared>,
    mut stopped: oneshot::Receiver<()>,
    ready: std::sync::mpsc::Sender<std::io::Result<()>>,
) {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut server = match ServerOptions::new().first_pipe_instance(true).create(&name) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    loop {
        let connected = tokio::select! {
            _ = &mut stopped => break,
            connected = server.connect() => connected,
        };
        let Ok(next) = ServerOptions::new().create(&name) else {
            break;
        };
        let client = std::mem::replace(&mut server, next);
        if connected.is_ok() {
            shared.connections.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(handle(client, shared.clone()));
        }
    }
}

/// A pipe name no other fake or test uses (Windows).
#[cfg(windows)]
fn unique_pipe_name(what: &str) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        r"\\.\pipe\nestwork-fake-{what}-{}-{}-{:016x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst),
        rand::random::<u64>()
    )
}

/// Unix: read the request fd-aware, as Rayfish reads every request
/// (rf:src/daemon/mesh/bootstrap.rs:1502-1506): `SendFileFd` carries the
/// open file as SCM_RIGHTS data.
#[cfg(unix)]
async fn handle(stream: tokio::net::UnixStream, shared: Arc<Shared>) {
    let read = tokio::time::timeout(READ_TIMEOUT, ipc::recv_with_fds(&stream)).await;
    let mut framed = ipc::framed(stream);
    let (request, fds) = match read {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => return undecodable(&mut framed).await,
        Err(_) => return,
    };
    let upload = match &request {
        IpcMessage::SendFileFd { filename, peer } => {
            Some(fd_upload(&shared, &request, filename, peer, fds).await)
        }
        _ => None,
    };
    respond(framed, request, upload, shared).await
}

/// Windows: read the request; a `SendFileBegin` is followed by its chunks
/// on the same pipe (rf:src/daemon/mesh/bootstrap.rs:1849-1945).
#[cfg(windows)]
async fn handle(stream: tokio::net::windows::named_pipe::NamedPipeServer, shared: Arc<Shared>) {
    let mut framed = ipc::framed(stream);
    let request = match tokio::time::timeout(READ_TIMEOUT, ipc::recv(&mut framed)).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => return undecodable(&mut framed).await,
        Err(_) => return,
    };
    let upload = match &request {
        IpcMessage::SendFileBegin { filename, peer, .. } => {
            Some(pipe_upload(&shared, &request, filename, peer, &mut framed).await)
        }
        _ => None,
    };
    respond(framed, request, upload, shared).await
}

/// Answer an undecodable request like the real daemon does.
async fn undecodable<S: AsyncRead + AsyncWrite + Unpin>(framed: &mut tokio_util_framed::Framed<S>) {
    let _ = ipc::send(
        framed,
        IpcMessage::Error {
            message: "fake ray: cannot decode request".into(),
        },
    )
    .await;
}

/// The caller check for a file send, then `None` to go on.
fn upload_refused(shared: &Shared, request: &IpcMessage) -> Option<Reply> {
    shared.script.lock().unwrap().state.reject_caller(request)
}

/// `SendFileFd` (rf:src/daemon/ipc_dispatch.rs:696-711,
/// rf:src/daemon/file_service.rs:1232-1286): the caller check, a
/// descriptor must come with it, it must be a regular file; then the bytes
/// are read from it and the offer is queued.
#[cfg(unix)]
async fn fd_upload(
    shared: &Shared,
    request: &IpcMessage,
    filename: &str,
    peer: &str,
    mut fds: Vec<std::os::fd::OwnedFd>,
) -> Reply {
    use tokio::io::AsyncReadExt;
    if let Some(refused) = upload_refused(shared, request) {
        return refused;
    }
    let Some(fd) = fds.pop() else {
        return Reply::error("SendFileFd request carried no file descriptor");
    };
    let file = std::fs::File::from(fd);
    match file.metadata() {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Reply::error("not a regular file"),
        Err(e) => return Reply::error(format!("cannot stat file: {e}")),
    }
    let mut data = Vec::new();
    if let Err(e) = tokio::fs::File::from_std(file).read_to_end(&mut data).await {
        return Reply::error(format!("blob store error: {e}"));
    }
    let mut script = shared.script.lock().unwrap();
    let script = &mut *script;
    script
        .state
        .files
        .send(script.roster.as_ref(), filename, peer, data)
}

/// `SendFileBegin` and its chunks (rf:src/daemon/mesh/bootstrap.rs:1885-1945):
/// the caller check first, then the name (1-255 bytes), then each chunk
/// within 30 s, at most 256 KiB, a non-final one never empty, at most
/// 4 GiB in all, any other frame refused; the final `done` chunk queues
/// the offer (`SendFileStaged` → `send_file_named`).
#[cfg(windows)]
async fn pipe_upload(
    shared: &Shared,
    request: &IpcMessage,
    filename: &str,
    peer: &str,
    framed: &mut tokio_util_framed::Framed<tokio::net::windows::named_pipe::NamedPipeServer>,
) -> Reply {
    if let Some(refused) = upload_refused(shared, request) {
        return refused;
    }
    let failed = |why: String| Reply::error(format!("in-band file upload failed: {why}"));
    if filename.is_empty() || filename.len() > 255 {
        return failed("invalid file name".into());
    }
    let mut data: Vec<u8> = Vec::new();
    loop {
        let frame = match tokio::time::timeout(files::CHUNK_WAIT, ipc::recv(framed)).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(e)) => return failed(format!("{e:#}")),
            Err(_) => return failed("timed out waiting for in-band file chunk".into()),
        };
        match frame {
            IpcMessage::SendFileChunk { data: chunk, done } => {
                if chunk.len() > files::MAX_CHUNK {
                    return failed("in-band file chunk exceeds 256 KiB".into());
                }
                if !done && chunk.is_empty() {
                    return failed("empty non-final file chunk".into());
                }
                if data.len() as u64 + chunk.len() as u64 > files::MAX_UPLOAD {
                    return failed("in-band file exceeds 4 GiB limit".into());
                }
                data.extend_from_slice(&chunk);
                if done {
                    break;
                }
            }
            other => return failed(format!("unexpected in-band file frame: {other:?}")),
        }
    }
    let mut script = shared.script.lock().unwrap();
    let script = &mut *script;
    script
        .state
        .files
        .send(script.roster.as_ref(), filename, peer, data)
}

/// Answer `request` (after any file upload: `upload` is its reply).
async fn respond<S: AsyncRead + AsyncWrite + Unpin>(
    mut framed: tokio_util_framed::Framed<S>,
    request: IpcMessage,
    upload: Option<Reply>,
    shared: Arc<Shared>,
) {
    // Same order as Rayfish: internal frames and path sends are refused
    // before the caller check (rf:src/daemon/mesh/bootstrap.rs:953-955,
    // 1850-1852; rf:src/daemon/ipc_dispatch.rs:72-78), then the caller
    // check (rf:src/daemon/ipc_dispatch.rs:52), then the handler's own
    // checks, then the scripted or stateful answer.
    let reply = upload.or_else(|| {
        let mut script = shared.script.lock().unwrap();
        let script = &mut *script;
        let early = matches!(
            request,
            IpcMessage::SendFileChunk { .. }
                | IpcMessage::SendFileStaged { .. }
                | IpcMessage::SendFile { .. }
        );
        if early {
            return script.state.files.answer(&request);
        }
        script
            .state
            .reject_caller(&request)
            .or_else(|| script.state.reject_node(script.roster.as_ref(), &request))
            .or_else(|| {
                script
                    .state
                    .reject_like_rayfish(script.roster.as_ref(), &request)
            })
            .or_else(|| script.reject_peer(&request))
            .or_else(|| script.next(&std::mem::discriminant(&request)))
            .or_else(|| script.state.answer_node(script.roster.as_ref(), &request))
            .or_else(|| script.state.answer(script.roster.as_ref(), &request))
            .or_else(|| script.state.admin.answer(script.roster.as_ref(), &request))
            .or_else(|| script.state.files.answer(&request))
    });
    let kind = kind_name(&request);
    shared.requests.lock().unwrap().push(request);
    let reply =
        reply.unwrap_or_else(|| Reply::error(format!("fake ray: no reply scripted for {kind}")));

    if !reply.delay.is_zero() {
        match &reply.ends {
            None => tokio::time::sleep(reply.delay).await,
            Some(ends) => {
                let deadline = std::time::Instant::now() + reply.delay;
                loop {
                    let now = std::time::Instant::now();
                    if now >= deadline || ends().is_some_and(|t| now >= t) {
                        break;
                    }
                    tokio::time::sleep((deadline - now).min(Duration::from_millis(10))).await;
                }
            }
        }
    }
    match reply.action {
        Action::Send(make) => {
            let _ = ipc::send(&mut framed, make()).await;
        }
        Action::Close => {}
        Action::Garbage => {
            // 0xc1 is the one byte msgpack never uses.
            let body = [0xc1u8, 0xff, 0x00, 0x13, 0x37, 0xde, 0xad, 0xbe];
            let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(&body);
            let _ = framed.get_mut().write_all(&bytes).await;
        }
        Action::Oversize => {
            let len = (ipc::MAX_FRAME_LEN as u32 + 1).to_be_bytes();
            let _ = framed.get_mut().write_all(&len).await;
            let _ = framed.get_mut().write_all(&[0x80; 4096]).await;
        }
        Action::Hang => std::future::pending::<()>().await,
    }
    let _ = framed.get_mut().shutdown().await;
}

/// Windows: a pipe name nobody serves (an open gets "not found", as for a
/// stopped Rayfish service). `dir` is not used: pipes live in their own
/// namespace.
#[cfg(windows)]
pub fn stale_socket(dir: &Path) -> PathBuf {
    let _ = dir;
    PathBuf::from(unique_pipe_name("stale"))
}

/// Windows: a pipe whose only instance a client holds, so every other open
/// gets `ERROR_PIPE_BUSY` until this is dropped. Must be made inside a tokio
/// runtime.
#[cfg(windows)]
pub struct BusyPipe {
    name: PathBuf,
    _server: tokio::net::windows::named_pipe::NamedPipeServer,
    _client: tokio::net::windows::named_pipe::NamedPipeClient,
}

#[cfg(windows)]
impl BusyPipe {
    pub fn new() -> Self {
        use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
        let name = unique_pipe_name("busy");
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .create(&name)
            .expect("create busy pipe");
        let client = ClientOptions::new()
            .open(&name)
            .expect("take the busy pipe's only instance");
        Self {
            name: PathBuf::from(name),
            _server: server,
            _client: client,
        }
    }

    pub fn name(&self) -> &Path {
        &self.name
    }
}

#[cfg(windows)]
impl Default for BusyPipe {
    fn default() -> Self {
        Self::new()
    }
}

/// A socket file nobody listens on (connect gets `ConnectionRefused`), in `dir`.
///
/// Dropping the listener is not enough: a child that another test thread is
/// spawning at that moment holds a copy of the listener's fd between fork and
/// exec (close-on-exec closes it only at exec). Until then the socket still
/// listens, so a connect succeeds and then sees a reset instead of
/// `ConnectionRefused`. Return only once a connect is refused: a socket whose
/// last fd is closed never listens again.
#[cfg(unix)]
pub fn stale_socket(dir: &Path) -> PathBuf {
    let path = dir.join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).expect("bind stale socket"));
    wait_until_refused(&path, Duration::from_secs(10));
    path
}

/// Wait until connecting to the Unix socket at `path` is refused (no
/// process holds its listener any more). Panics after `deadline`.
#[cfg(unix)]
fn wait_until_refused(path: &Path, deadline: Duration) {
    let until = std::time::Instant::now() + deadline;
    loop {
        match std::os::unix::net::UnixStream::connect(path) {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return,
            Ok(_) if std::time::Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            other => panic!("{} still accepts connections: {other:?}", path.display()),
        }
    }
}

// ---------------------------------------------------------------------------
// S2: network state and Rayfish's checks for the change requests Nestwork
// sends. Every refusal text below is copied from Rayfish v0.5.21; the line is
// cited next to it.

/// Rayfish's refusal for a non-operator on a standalone daemon
/// (rf:src/daemon/ipc_dispatch.rs:134-139).
#[cfg(unix)]
pub const NOT_OPERATOR_MESSAGE: &str = "permission denied: this user is not authorized to control rayfish.\n\
     Grant access with: sudo ray set-operator <user>";

/// The Windows service's refusal for a non-operator
/// (rf:src/daemon/ipc_dispatch.rs:140-145).
#[cfg(windows)]
pub const NOT_OPERATOR_MESSAGE: &str = "permission denied: this user is not authorized to control rayfish.\n\
     Grant access from an Administrator terminal with: ray set-operator <user>";

/// Rayfish's refusal in macOS app mode for a user other than the one who
/// connected the app (rf:src/daemon/mesh/bootstrap.rs:990-992).
pub const APP_MODE_MESSAGE: &str =
    "permission denied: run ray as the macOS user who connected the Rayfish app";

/// Who the fake daemon thinks is calling, for change requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Auth {
    /// Root or the configured operator: everything allowed.
    #[default]
    Operator,
    /// Standalone daemon, caller is not the operator: [`NOT_OPERATOR_MESSAGE`].
    NotOperator,
    /// macOS app mode, caller is not the user who connected the app:
    /// [`APP_MODE_MESSAGE`].
    AppOtherUser,
}

/// One invite in the fake coordinator's ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeInvite {
    pub id: String,
    /// `pending`, `redeemed`, `revoked`, `expired` (single-use) or
    /// `active`, `revoked`, `expired` (reusable), as Rayfish lists them
    /// (rf:src/invite.rs:476-500, rf:src/daemon/mesh/invite.rs:196-203).
    pub status: String,
    pub created: u64,
    pub expires: u64,
    pub redeemer: Option<String>,
    pub hostname: Option<String>,
    pub reusable: bool,
}

impl FakeInvite {
    /// An unused single-use invite.
    pub fn pending(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            status: "pending".into(),
            created: 1_700_000_000,
            expires: 1_700_604_800,
            redeemer: None,
            hostname: None,
            reusable: false,
        }
    }

    pub fn status(mut self, status: &str) -> Self {
        self.status = status.to_owned();
        self
    }

    pub fn reusable(mut self) -> Self {
        self.reusable = true;
        if self.status == "pending" {
            self.status = "active".into();
        }
        self
    }
}

/// One mesh SSH allow entry: `(peer, users)`.
pub type SshRule = (String, Vec<String>);

/// One pending join request in the fake coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakePending {
    pub seed: u8,
    pub hostname: Option<String>,
    pub denied: bool,
}

#[derive(Debug, Clone)]
struct FakeSsh {
    enabled: bool,
    port: u16,
    networks: Vec<(String, Vec<SshAllowView>)>,
}

impl Default for FakeSsh {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 22,
            networks: Vec::new(),
        }
    }
}

/// One firewall rule, like Rayfish's `FirewallRule` (rf:src/firewall.rs):
/// `port` None = any port; `peer` None = any peer, else a full id hex.
/// `origin` is `RuleOrigin` as `rule_view` shows it: None = `Local`,
/// `Some("ssh")` = `Ssh`, `Some(net)` = `Network(net)` (rf:src/firewall.rs:163-174).
#[derive(Debug, Clone, PartialEq)]
struct FakeFwRule {
    direction: Direction,
    action: FwAction,
    protocol: Protocol,
    port: Option<(u16, u16)>,
    peer: Option<String>,
    network: Option<String>,
    origin: Option<String>,
}

impl FakeFwRule {
    /// `same_selector`: everything but the action and origin (rf:src/firewall.rs:206-212).
    fn same_selector(&self, other: &Self) -> bool {
        self.direction == other.direction
            && self.protocol == other.protocol
            && self.port == other.port
            && self.peer == other.peer
            && self.network == other.network
    }

    /// `rule_view` (rf:src/firewall.rs:1196-1229): the peer as its short id
    /// (`fmt_short`, 10 hex), the port as `*`, `443` or `8000-9000`.
    fn view(&self) -> FirewallRuleView {
        FirewallRuleView {
            direction: self.direction,
            action: self.action,
            protocol: self.protocol,
            port: match self.port {
                None => "*".into(),
                Some((a, b)) if a == b => a.to_string(),
                Some((a, b)) => format!("{a}-{b}"),
            },
            peer: self
                .peer
                .as_deref()
                .map_or_else(|| "any".into(), |p| p[..10].to_owned()),
            network: self.network.clone().unwrap_or_else(|| "any".into()),
            suggested_by: self.origin.clone(),
        }
    }
}

/// Where a seeded rule came from: Rayfish's `RuleOrigin`
/// (rf:src/firewall.rs:155-175). The mesh SSH passthrough (`Ssh`) has its
/// own helper, [`FakeRay::add_ssh_passthrough_rule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeOrigin {
    /// Added on this machine (`FirewallAdd`); `FirewallShow` gives
    /// `suggested_by: None` (rf:src/firewall.rs:1215-1219).
    Local,
    /// Installed from network `net`'s suggestions; shown
    /// `suggested_by: Some(net)`.
    Network(String),
}

/// A firewall rule for [`FakeRay::add_rule`], with the fields of Rayfish's
/// `FirewallRule` (rf:src/firewall.rs:230-245) and only values it can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeRule {
    pub direction: Direction,
    pub action: FwAction,
    pub protocol: Protocol,
    /// `None`: no port filter, shown `*`. `Some((a, b))`: ports `a..=b`
    /// with `a <= b` (rf:src/firewall.rs:957-963), shown `a` or `a-b`; so
    /// `--port '*'` = `(0, 65535)` shows `0-65535`
    /// (rf:src/firewall.rs:1209-1213).
    pub port: Option<(u16, u16)>,
    /// `None`: any peer. Else a full id (64 hex), shown as its first 10
    /// characters (`fmt_short`, rf:src/firewall.rs:1198-1199).
    pub peer: Option<String>,
    /// `None`: every network, shown `any` (rf:src/firewall.rs:1214).
    pub network: Option<String>,
    pub origin: FakeOrigin,
}

impl FakeRule {
    /// `direction action protocol`, no port, peer or network filter, local.
    pub fn new(direction: Direction, action: FwAction, protocol: Protocol) -> Self {
        Self {
            direction,
            action,
            protocol,
            port: None,
            peer: None,
            network: None,
            origin: FakeOrigin::Local,
        }
    }

    /// The rule `FirewallAdd { In, Allow, Any, port: None, peer: None,
    /// network: Some(network) }` installs: shown `in allow any * any
    /// <network>`, local.
    pub fn open(network: &str) -> Self {
        Self::new(Direction::In, FwAction::Allow, Protocol::Any).network(network)
    }

    /// Ports `start..=end`.
    pub fn ports(mut self, start: u16, end: u16) -> Self {
        self.port = Some((start, end));
        self
    }

    /// One peer, by full id (64 hex).
    pub fn peer(mut self, id: &str) -> Self {
        self.peer = Some(id.to_owned());
        self
    }

    pub fn network(mut self, network: &str) -> Self {
        self.network = Some(network.to_owned());
        self
    }

    /// Installed from `network`'s suggestions.
    pub fn suggested_by(mut self, network: &str) -> Self {
        self.origin = FakeOrigin::Network(network.to_owned());
        self
    }

    /// Panics unless Rayfish can hold this rule; returns the stored form.
    fn checked(self) -> FakeFwRule {
        if let Some((a, b)) = self.port {
            assert!(a <= b, "start port ({a}) must be <= end port ({b})");
        }
        if let Some(p) = &self.peer {
            assert!(
                p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()),
                "a rule's peer is a full id (64 hex), got {p:?}"
            );
        }
        let origin = match self.origin {
            FakeOrigin::Local => None,
            FakeOrigin::Network(net) => {
                // `materialize_suggestions`: inbound, scoped to the suggesting
                // network (rf:src/firewall.rs:1166-1174); `icmp`/`any` carry no
                // port, `tcp`/`udp` always one (rf:src/firewall.rs:1003-1033).
                assert_eq!(self.direction, Direction::In, "suggested rules are inbound");
                assert_eq!(
                    self.network.as_deref(),
                    Some(net.as_str()),
                    "a suggested rule is scoped to the network that suggested it"
                );
                assert_eq!(
                    self.port.is_none(),
                    matches!(self.protocol, Protocol::Icmp | Protocol::Any),
                    "suggested icmp/any rules have no port; tcp/udp rules have one"
                );
                Some(net)
            }
        };
        FakeFwRule {
            direction: self.direction,
            action: self.action,
            protocol: self.protocol,
            port: self.port,
            peer: self.peer,
            network: self.network,
            origin,
        }
    }
}

/// A fresh Rayfish firewall: inbound deny, outbound allow, and the seeded
/// "allow in icmp" rule as the only rule (rf:src/firewall.rs:294-317).
#[derive(Debug, Clone)]
struct FakeFirewall {
    rules: Vec<FakeFwRule>,
    default_inbound: FwAction,
    disabled: bool,
}

impl Default for FakeFirewall {
    fn default() -> Self {
        Self {
            rules: vec![FakeFwRule {
                direction: Direction::In,
                action: FwAction::Allow,
                protocol: Protocol::Icmp,
                port: None,
                peer: None,
                network: None,
                origin: None,
            }],
            default_inbound: FwAction::Deny,
            disabled: false,
        }
    }
}

/// `parse_port_list` / `parse_port_range` with their exact error texts
/// (anyhow `to_string` shows the outer context only)
/// (rf:src/firewall.rs:948-993).
fn parse_port_list(spec: &str) -> Result<Vec<(u16, u16)>, String> {
    let mut out = Vec::new();
    for item in spec.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        if item == "*" {
            out.push((0, u16::MAX));
        } else if let Some((a, b)) = item.split_once('-') {
            let a: u16 = a.parse().map_err(|_| "invalid start port".to_owned())?;
            let b: u16 = b.parse().map_err(|_| "invalid end port".to_owned())?;
            if a > b {
                return Err(format!("start port ({a}) must be <= end port ({b})"));
            }
            out.push((a, b));
        } else {
            let p: u16 = item.parse().map_err(|_| "invalid port number".to_owned())?;
            out.push((p, p));
        }
    }
    if out.is_empty() {
        return Err("no valid port given".into());
    }
    Ok(out)
}

/// What `firewall_add` builds from a `FirewallAdd` before it edits the
/// config: one port range per list item, and the peer resolved flexibly then
/// mapped by direction (rf:src/daemon/mesh/firewall.rs:21-67).
type FwAddPlan = (Vec<Option<(u16, u16)>>, Option<String>);

fn firewall_add_plan(
    roster: Option<&FakeStatus>,
    direction: Direction,
    port: Option<&str>,
    peer: Option<&str>,
) -> Result<FwAddPlan, String> {
    let ports = match port {
        Some(spec) => parse_port_list(spec)?.into_iter().map(Some).collect(),
        None => vec![None],
    };
    let peer = match peer {
        None => None,
        Some(sel) => {
            let device = roster
                .and_then(|r| r.resolve_flexible(sel))
                .ok_or_else(|| {
                    format!("unknown peer '{sel}' (try a hostname, mesh IP, short id, or identity)")
                })?;
            // Inbound matches the user identity, outbound the device
            // (rf:src/daemon/mesh/firewall.rs:52-58).
            Some(match direction {
                Direction::In => roster.map_or(device.clone(), |r| r.user_of(&device)),
                Direction::Out => device,
            })
        }
    };
    Ok((ports, peer))
}

/// Mutable network state behind the S2 requests.
#[derive(Debug, Default)]
struct FakeState {
    auth: Auth,
    invites: HashMap<String, Vec<FakeInvite>>,
    pending: HashMap<String, Vec<FakePending>>,
    ssh: FakeSsh,
    firewall: FakeFirewall,
    minted: u32,
    /// S-M1: data plane on/off, app mode, created networks.
    node: FakeNode,
    /// F-1: offers, sends, transfers.
    files: files::FakeFiles,
    /// R-1: every name `SetHostname` applied, as (network, name), in order.
    hostnames: Vec<(String, String)>,
    /// R-1: networks whose `SetHostname` fails to save the config.
    hostname_save_fails: Vec<String>,
    /// C-1: co-coordinator grants per network.
    admin: admin::AdminState,
}

/// Rayfish's open reads (rf:src/daemon/ipc_dispatch.rs:15-42).
pub fn is_open_read(req: &IpcMessage) -> bool {
    matches!(
        req,
        IpcMessage::Status
            | IpcMessage::Report
            | IpcMessage::Logs { .. }
            | IpcMessage::FirewallShow
            | IpcMessage::FirewallTest { .. }
            | IpcMessage::FirewallSuggestions { .. }
            | IpcMessage::FirewallPending { .. }
            | IpcMessage::FirewallSshShow
            | IpcMessage::ExitNodeStatus { .. }
            | IpcMessage::ListFiles
            | IpcMessage::Connections
            | IpcMessage::Invitations
            | IpcMessage::Requests { .. }
            | IpcMessage::Ping { .. }
            | IpcMessage::Netcheck
            | IpcMessage::AliasList { .. }
            | IpcMessage::GroupList
            | IpcMessage::ListPairedDevices
            | IpcMessage::MachineEnrollmentList
            | IpcMessage::ControllerList
            | IpcMessage::ManagedMachines { .. }
            | IpcMessage::ListLanPeers
            | IpcMessage::ConfigGet { .. }
            | IpcMessage::NetConfigGet { .. }
    )
}

/// `s` parsed as a Rayfish `EndpointId` (the type is not nameable from
/// `ray_proto`, so it is taken from a `PeerStatus` field), in canonical hex.
/// Rayfish's hostname rule (rf:src/hostname.rs:116-125): 1-63 characters
/// of `a-z`, `0-9` and `-`, not starting or ending with `-`.
fn is_valid_hostname(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn parse_endpoint(s: &str) -> Option<String> {
    fn go<T: FromStr + ToString>(_like: &T, s: &str) -> Option<String> {
        s.parse::<T>().ok().map(|t| t.to_string())
    }
    go(&peer(1, None, PeerState::Idle).endpoint_id, s)
}

fn err(message: impl Into<String>) -> Option<Reply> {
    Some(Reply::error(message))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A valid invite code for network key `endpoint_id(net_seed)`, minted by
/// coordinator `endpoint_id(coord_seed)`, with a 16-byte secret of `secret`.
pub fn invite_code(net_seed: u8, coord_seed: u8, secret: u8) -> String {
    ray_proto::invite::encode_invite_code(
        &endpoint_id(net_seed),
        &endpoint_id(coord_seed),
        &[secret; ray_proto::invite::SECRET_LEN],
    )
}

impl FakeState {
    /// Rayfish's caller check: open reads pass, everything else needs the
    /// operator (rf:src/daemon/ipc_dispatch.rs:52-131; app mode
    /// rf:src/daemon/mesh/bootstrap.rs:949-993).
    fn reject_caller(&self, req: &IpcMessage) -> Option<Reply> {
        if is_open_read(req) {
            return None;
        }
        match self.auth {
            Auth::Operator => None,
            Auth::NotOperator => err(NOT_OPERATOR_MESSAGE),
            Auth::AppOtherUser => err(APP_MODE_MESSAGE),
        }
    }

    /// The handler checks Rayfish runs before acting, for every request S2
    /// sends. `None` = Rayfish would go on.
    fn reject_like_rayfish(&self, roster: Option<&FakeStatus>, req: &IpcMessage) -> Option<Reply> {
        let net = |name: &str| roster.and_then(|r| r.networks.iter().find(|n| n.name == name));
        let coord = |n: &NetworkStatus| n.role == NetworkRole::Coordinator;
        match req {
            IpcMessage::InviteCreate {
                network,
                hostname,
                reusable,
                ..
            } => {
                if *reusable {
                    // rf:src/daemon/mesh/invite.rs:114-127
                    if hostname.is_some() {
                        return err(
                            "a reusable key cannot bind a hostname (a multi-use key admits many \
                             machines); drop --hostname or omit --reusable",
                        );
                    }
                    let Some(n) = net(network) else {
                        return err(format!("network '{network}' not active"));
                    };
                    if !coord(n) {
                        return err(
                            "only a coordinator (network key holder) can mint a reusable key",
                        );
                    }
                    None
                } else {
                    coordinator_handle(net(network), network)
                }
            }
            // rf:src/daemon/mesh/invite.rs:161-180
            IpcMessage::InviteList { network } => match net(network) {
                None => err(format!("network '{network}' not active")),
                Some(n) if !coord(n) => err(format!(
                    "only a coordinator (network key holder) can list invites for '{network}'"
                )),
                Some(_) => None,
            },
            // rf:src/daemon/mesh/invite.rs:220-236
            IpcMessage::InviteRevoke { network, .. } => match net(network) {
                None => err(format!("network '{network}' not active")),
                Some(n) if !coord(n) => err(format!(
                    "only a coordinator (network key holder) can revoke invites for '{network}'"
                )),
                Some(_) => None,
            },
            // rf:src/daemon/mesh/invite.rs:266-274
            IpcMessage::Requests { network } => match net(network) {
                None => err(format!("network '{network}' not active")),
                Some(n) if !coord(n) => err(format!(
                    "only the coordinator of '{network}' has join requests"
                )),
                Some(_) => None,
            },
            // rf:src/daemon/mesh/invite.rs:289-301, 344-357
            IpcMessage::AcceptRequest { network, id } | IpcMessage::DenyRequest { network, id } => {
                if let Some(r) = coordinator_handle(net(network), network) {
                    return Some(r);
                }
                match self.pending_match(network, id) {
                    Ok(Some(_)) => None,
                    Ok(None) => err(format!("no pending request matching '{id}'")),
                    Err(()) => err(format!("pending request '{id}' is ambiguous")),
                }
            }
            // rf:src/daemon/mesh/runtime.rs:517-569
            IpcMessage::Kick { network, peer, .. } => {
                let Some(n) = net(network) else {
                    return err(format!("network '{network}' not found"));
                };
                if !coord(n) {
                    return err("only a coordinator (network key holder) can kick a member");
                }
                // rf:src/daemon/mesh/runtime.rs:535-540
                if n.mode == Some(GroupMode::Open) {
                    return err(format!(
                        "'{network}' is an open network — a kicked peer can re-join immediately. \
                         Kicking only takes effect on a closed network."
                    ));
                }
                let roster = roster?;
                let Some(id) = roster.resolve_in_network(network, peer) else {
                    return err(format!("could not resolve peer '{peer}'"));
                };
                if id == endpoint_hex(roster.seed) {
                    return err("cannot kick yourself — use `ray leave` or `ray nuke`");
                }
                let p = n.peers.iter().find(|p| p.endpoint_id.to_string() == id)?;
                if p.is_coordinator {
                    return err(format!(
                        "'{}' is a coordinator (holds the network key); kicking can't remove \
                         its access. Revoke the key instead.",
                        kick_display(p)
                    ));
                }
                None
            }
            // rf:src/daemon/mesh/firewall.rs:741-806
            IpcMessage::FirewallSshAllow { network, peer, .. } => {
                if self.ssh_entry(roster, network, peer).is_none() {
                    return err(format!("could not resolve peer: {peer}"));
                }
                if net(network).is_none() {
                    return err(format!("no such network: {network}"));
                }
                None
            }
            // rf:src/daemon/mesh/firewall.rs:21-67 (checks before the edit)
            IpcMessage::FirewallAdd {
                direction,
                port,
                peer,
                ..
            } => firewall_add_plan(roster, *direction, port.as_deref(), peer.as_deref())
                .err()
                .and_then(err),
            // rf:src/daemon/mesh/firewall.rs:111-126
            IpcMessage::FirewallRemove { index } => {
                let len = self.firewall.rules.len();
                if *index >= len {
                    return err(format!("index {index} out of range (have {len} rules)"));
                }
                None
            }
            // R-1: the name first, then the network
            // (rf:src/daemon/mod.rs:1184-1199).
            IpcMessage::SetHostname { network, hostname } => {
                if !is_valid_hostname(hostname) {
                    return err("invalid hostname (lowercase ASCII, 1-63 chars)");
                }
                if net(network).is_none() {
                    return err(format!("network '{network}' not found"));
                }
                None
            }
            // What `ray join <code>` sends (rf:src/cli/network.rs:88-112):
            // a key that parses, the 16-byte secret and the coordinator.
            IpcMessage::Join {
                network_key,
                invite,
                coordinator,
                hostname,
                ..
            } => {
                let key_ok = parse_endpoint(network_key).is_some();
                let invite_ok = invite
                    .as_ref()
                    .is_some_and(|s| s.len() == ray_proto::invite::SECRET_LEN);
                if !key_ok || !invite_ok || coordinator.is_none() {
                    return err(
                        "fake ray: Join without a decoded invite (network key, secret, coordinator)",
                    );
                }
                // rf:src/daemon/mesh/create_join.rs:686-691 (Rayfish checks it
                // after fetching the network; the join fails either way)
                match hostname {
                    Some(h) if !is_valid_hostname(h) => err(format!(
                        "invalid hostname '{h}': use 1-63 lowercase ASCII letters, digits, or \
                         hyphens (no leading/trailing hyphen)"
                    )),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `resolve_named_identity` over the undenied pending requests: exact
    /// hostname first, then a full or short id prefix
    /// (rf:src/daemon/mod.rs:522-551, rf:src/daemon/mesh/invite.rs:7-17).
    fn pending_match(&self, network: &str, selector: &str) -> Result<Option<u8>, ()> {
        let list: Vec<&FakePending> = self
            .pending
            .get(network)
            .map(|l| l.iter().filter(|p| !p.denied).collect())
            .unwrap_or_default();
        let named: Vec<u8> = list
            .iter()
            .filter(|p| p.hostname.as_deref() == Some(selector))
            .map(|p| p.seed)
            .collect();
        match named.as_slice() {
            [one] => return Ok(Some(*one)),
            [] => {}
            _ => return Err(()),
        }
        let ids: Vec<u8> = list
            .iter()
            .filter(|p| {
                endpoint_hex(p.seed).starts_with(selector)
                    || short_hex(p.seed).starts_with(selector)
            })
            .map(|p| p.seed)
            .collect();
        match ids.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(*one)),
            _ => Err(()),
        }
    }

    /// The allow-list entry Rayfish would store for `peer`: `*` or an
    /// existing rule's literal, else the peer resolved in the network or a
    /// parsable endpoint id, stored as that device's user identity
    /// (rf:src/daemon/mesh/firewall.rs:754-796).
    fn ssh_entry(&self, roster: Option<&FakeStatus>, network: &str, peer: &str) -> Option<String> {
        let existing = self
            .ssh
            .networks
            .iter()
            .any(|(n, rules)| n == network && rules.iter().any(|r| r.peer == peer));
        if peer == "*" || existing {
            return Some(peer.to_owned());
        }
        // Stored as the device's **user identity**: device_user_map.resolve
        // (rf:src/daemon/mesh/firewall.rs:784-791,
        // rf:src/peers/device_user_map.rs:31-36).
        let device = roster
            .and_then(|r| r.resolve_in_network(network, peer))
            .or_else(|| parse_endpoint(peer))?;
        Some(roster.map_or(device.clone(), |r| r.user_of(&device)))
    }

    /// The answer when nothing was scripted: act on the state like Rayfish.
    fn answer(&mut self, roster: Option<&FakeStatus>, req: &IpcMessage) -> Option<Reply> {
        match req {
            // rf:src/daemon/mesh/invite.rs:49-160
            IpcMessage::InviteCreate {
                network,
                expires_secs,
                hostname,
                reusable,
            } => {
                self.minted += 1;
                let n = self.minted;
                let id = format!("{:08x}", 0xa000_0000u32 + n);
                let created = now_secs();
                self.invites
                    .entry(network.clone())
                    .or_default()
                    .push(FakeInvite {
                        id: id.clone(),
                        status: if *reusable { "active" } else { "pending" }.into(),
                        created,
                        expires: created.saturating_add(*expires_secs),
                        redeemer: None,
                        hostname: hostname.clone(),
                        reusable: *reusable,
                    });
                let coord = roster.map_or(1, |r| r.seed);
                let code = invite_code(200, coord, n as u8);
                let expires_secs = *expires_secs;
                Some(Reply::with(move || IpcMessage::InviteCreated {
                    code: code.clone(),
                    id: id.clone(),
                    expires_secs,
                }))
            }
            IpcMessage::InviteList { network } => {
                let list = self.invites.get(network).cloned().unwrap_or_default();
                Some(Reply::with(move || IpcMessage::InviteListResponse {
                    invites: list
                        .iter()
                        .map(|i| InviteInfo {
                            id: i.id.clone(),
                            status: i.status.clone(),
                            created: i.created,
                            expires: i.expires,
                            redeemer: i.redeemer.clone(),
                            hostname: i.hostname.clone(),
                            reusable: i.reusable,
                        })
                        .collect(),
                }))
            }
            // Reusable keys first, then the single-use ledger; a repeated
            // revoke answers Ok again (rf:src/daemon/mesh/invite.rs:237-263,
            // rf:src/membership.rs:604-621, rf:src/invite.rs:408-427).
            IpcMessage::InviteRevoke { network, id } => {
                let list = self.invites.entry(network.clone()).or_default();
                let reusable: Vec<usize> = (0..list.len())
                    .filter(|&i| list[i].reusable && list[i].id.starts_with(id.as_str()))
                    .collect();
                if let [one] = reusable.as_slice() {
                    list[*one].status = "revoked".into();
                    return Some(Reply::ok(format!(
                        "revoked reusable key '{id}' (propagating to all admins)"
                    )));
                }
                let single: Vec<usize> = (0..list.len())
                    .filter(|&i| !list[i].reusable && list[i].id.starts_with(id.as_str()))
                    .collect();
                match single.as_slice() {
                    [] => err(format!("no invite matching '{id}'")),
                    [one] if list[*one].status == "redeemed" => {
                        err("cannot revoke an already-used invite")
                    }
                    [one] => {
                        list[*one].status = "revoked".into();
                        Some(Reply::ok(format!("revoked invite '{id}'")))
                    }
                    _ => err(format!("ambiguous invite id '{id}'")),
                }
            }
            IpcMessage::Requests { network } => {
                let list: Vec<FakePending> = self
                    .pending
                    .get(network)
                    .map(|l| l.iter().filter(|p| !p.denied).cloned().collect())
                    .unwrap_or_default();
                Some(Reply::with(move || IpcMessage::PendingRequests {
                    requests: list
                        .iter()
                        .map(|p| PendingRequestInfo {
                            short_id: short_hex(p.seed),
                            hostname: p.hostname.clone(),
                            waiting_secs: 42,
                        })
                        .collect(),
                }))
            }
            IpcMessage::AcceptRequest { network, id } => {
                let seed = self.pending_match(network, id).ok()??;
                if let Some(l) = self.pending.get_mut(network) {
                    l.retain(|p| p.seed != seed);
                }
                Some(Reply::ok(format!(
                    "accepted {} — they'll join shortly",
                    short_hex(seed)
                )))
            }
            IpcMessage::DenyRequest { network, id } => {
                let seed = self.pending_match(network, id).ok()??;
                if let Some(p) = self
                    .pending
                    .get_mut(network)
                    .and_then(|l| l.iter_mut().find(|p| p.seed == seed && !p.denied))
                {
                    p.denied = true;
                }
                Some(Reply::ok(format!("denied {}", short_hex(seed))))
            }
            IpcMessage::Kick { network, peer, .. } => {
                let roster = roster?;
                let id = roster.resolve_in_network(network, peer)?;
                let p = roster
                    .networks
                    .iter()
                    .filter(|n| &n.name == network)
                    .flat_map(|n| n.peers.iter())
                    .find(|p| p.endpoint_id.to_string() == id)?;
                Some(Reply::ok(format!(
                    "kicked '{}' from '{network}'",
                    kick_display(p)
                )))
            }
            // rf:src/daemon/mesh/firewall.rs:797-846
            IpcMessage::FirewallSshAllow {
                network,
                peer,
                users,
                allow,
            } => {
                let entry = self.ssh_entry(roster, network, peer)?;
                let idx = match self.ssh.networks.iter().position(|(n, _)| n == network) {
                    Some(i) => i,
                    None => {
                        self.ssh.networks.push((network.clone(), Vec::new()));
                        self.ssh.networks.len() - 1
                    }
                };
                let rules = &mut self.ssh.networks[idx].1;
                rules.retain(|r| r.peer != entry);
                let mut message = if *allow {
                    rules.push(SshAllowView {
                        peer: entry,
                        users: users.clone(),
                    });
                    let as_users = match users.as_slice() {
                        [] => " as any non-root user".to_owned(),
                        u if u.iter().any(|x| x == "*") => " as any user".to_owned(),
                        u => format!(" as {}", u.join(",")),
                    };
                    format!("ssh allow {peer} on {network}{as_users}")
                } else {
                    format!("ssh deny {peer} on {network}")
                };
                self.ssh.networks.retain(|(_, r)| !r.is_empty());
                if *allow && !self.ssh.enabled {
                    message.push_str(
                        "\n\nmesh SSH is off, so this rule is not in effect yet. \
                         Start the server with `ray firewall ssh on`.",
                    );
                }
                Some(Reply::ok(message))
            }
            // rf:src/daemon/mesh/firewall.rs:68-109
            IpcMessage::FirewallAdd {
                direction,
                action,
                protocol,
                port,
                peer,
                network,
            } => {
                let (ports, peer) =
                    firewall_add_plan(roster, *direction, port.as_deref(), peer.as_deref()).ok()?;
                for port in &ports {
                    let rule = FakeFwRule {
                        direction: *direction,
                        action: *action,
                        protocol: *protocol,
                        port: *port,
                        peer: peer.clone(),
                        network: network.clone(),
                        origin: None,
                    };
                    self.firewall.rules.retain(|r| !r.same_selector(&rule));
                    self.firewall.rules.insert(0, rule);
                }
                let count = ports.len();
                let plural = if count == 1 { "rule" } else { "rules" };
                let unknown = network
                    .as_deref()
                    .filter(|n| !roster.is_some_and(|r| r.networks.iter().any(|x| &x.name == n)));
                Some(Reply::ok(match unknown {
                    Some(n) => {
                        format!("{count} {plural} added (note: not currently on network '{n}')")
                    }
                    None => format!("{count} {plural} added"),
                }))
            }
            // rf:src/daemon/mesh/firewall.rs:111-126
            IpcMessage::FirewallRemove { index } => {
                if *index >= self.firewall.rules.len() {
                    return None;
                }
                self.firewall.rules.remove(*index);
                Some(Reply::ok("rule removed"))
            }
            // rf:src/daemon/mesh/firewall.rs:128-137, ray-proto/src/ipc.rs:637-651
            IpcMessage::FirewallShow => {
                let rules: Vec<FirewallRuleView> =
                    self.firewall.rules.iter().map(FakeFwRule::view).collect();
                let (default_inbound, disabled) =
                    (self.firewall.default_inbound, self.firewall.disabled);
                Some(Reply::with(move || IpcMessage::FirewallState {
                    default_inbound,
                    default_outbound: FwAction::Allow,
                    reject: false,
                    disabled,
                    rules: rules.clone(),
                }))
            }
            IpcMessage::FirewallSshShow => {
                let ssh = self.ssh.clone();
                Some(Reply::with(move || IpcMessage::FirewallSshState {
                    enabled: ssh.enabled,
                    port: ssh.port,
                    networks: ssh.networks.clone(),
                }))
            }
            // R-1: `set_hostname` (rf:src/daemon/mod.rs:1181-1278), after
            // the checks in `reject_like_rayfish`.
            IpcMessage::SetHostname { network, hostname } => {
                let net = roster.and_then(|r| r.networks.iter().find(|n| &n.name == network))?;
                // A coordinator resolves a clash against the other members'
                // names at once; a member takes the name as asked
                // (rf:src/daemon/mod.rs:1206-1212).
                let new = if net.role == NetworkRole::Coordinator {
                    let taken: Vec<&str> = net
                        .peers
                        .iter()
                        .filter_map(|p| p.hostname.as_deref())
                        .collect();
                    resolve_collision(hostname, &taken)
                } else {
                    hostname.clone()
                };
                // The config is saved first; a failed save changes nothing
                // (rf:src/daemon/mod.rs:1219-1229).
                if self.hostname_save_fails.contains(network) {
                    return err("could not save hostname: fake ray: disk full");
                }
                self.hostnames.push((network.clone(), new.clone()));
                // rf:src/daemon/mod.rs:1276-1277
                Some(Reply::ok(format!(
                    "hostname set to {new} ({new}.{network}.ray)"
                )))
            }
            _ => None,
        }
    }
}

/// Rayfish's `resolve_collision` (rf:src/hostname.rs:158-172): `desired`
/// if free, else the first free `<desired>-<n>`, the base cut so the result
/// fits 63 characters.
fn resolve_collision(desired: &str, taken: &[&str]) -> String {
    if !taken.contains(&desired) {
        return desired.to_owned();
    }
    for i in 1u32.. {
        let suffix = format!("-{i}");
        let base: String = desired.chars().take(63 - suffix.len()).collect();
        let candidate = format!("{}{suffix}", base.trim_end_matches('-'));
        if !taken.contains(&candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

/// `coordinator_handle` (rf:src/daemon/network_registry.rs:1245-1258).
fn coordinator_handle(net: Option<&NetworkStatus>, network: &str) -> Option<Reply> {
    match net {
        None => err(format!("network '{network}' not active")),
        Some(n) if n.role != NetworkRole::Coordinator => err(format!(
            "only the coordinator of '{network}' can manage invites/requests"
        )),
        Some(_) => None,
    }
}

/// The name a kick message uses: hostname, else short id
/// (rf:src/daemon/mesh/runtime.rs:71-74).
fn kick_display(p: &PeerStatus) -> String {
    p.hostname
        .clone()
        .unwrap_or_else(|| p.endpoint_id.fmt_short().to_string())
}

impl Reply {
    /// `KickConfirm` listing `(hostname, seed)` rows: the user holds several
    /// devices and nothing was removed (rf:ray-proto/src/ipc.rs:579-587).
    pub fn kick_confirm(network: &str, rows: Vec<(Option<&str>, u8)>) -> Self {
        let network = network.to_owned();
        let rows: Vec<(Option<String>, u8)> = rows
            .into_iter()
            .map(|(h, s)| (h.map(str::to_owned), s))
            .collect();
        Self::with(move || IpcMessage::KickConfirm {
            network: network.clone(),
            display: rows[0].0.clone().unwrap_or_else(|| short_hex(rows[0].1)),
            targets: rows
                .iter()
                .enumerate()
                .map(|(i, (h, s))| KickTarget {
                    hostname: h.clone(),
                    short_id: short_hex(*s),
                    primary: i == 0,
                })
                .collect(),
        })
    }

    /// `Joined { name, my_ipv6 }`.
    pub fn joined(name: &str, my_ipv6: Ipv6Addr) -> Self {
        let name = name.to_owned();
        Self::with(move || IpcMessage::Joined {
            name: name.clone(),
            my_ipv6,
        })
    }
}

// ---------------------------------------------------------------------------
// S-M1: Create, Up, Down. Texts copied from Rayfish v0.5.21, line cited next
// to each.

/// The packet tunnel's refusal of `Up`/`Down`/`Shutdown`
/// (rf:src/daemon/mesh/bootstrap.rs:1585).
pub const APP_LIFECYCLE_MESSAGE: &str =
    "Use the Rayfish app to connect, disconnect, or quit this packet tunnel";

/// Node-level state behind `Create`/`Up`/`Down`.
#[derive(Debug)]
struct FakeNode {
    /// Data plane up (`NodeStatus.active`).
    active: bool,
    /// Rayfish.app packet tunnel instead of the standalone daemon.
    app_mode: bool,
    /// Networks made by `Create` (live from then on).
    created: Vec<String>,
}

impl Default for FakeNode {
    fn default() -> Self {
        Self {
            active: true,
            app_mode: false,
            created: Vec::new(),
        }
    }
}

impl FakeState {
    /// Rayfish's checks for `Create`/`Up`/`Down`, after the caller check and
    /// before the handler acts. `None` = Rayfish would go on.
    fn reject_node(&self, roster: Option<&FakeStatus>, req: &IpcMessage) -> Option<Reply> {
        match req {
            // rf:src/daemon/mesh/bootstrap.rs:1580-1586 (only after
            // check_authorized passed, :1579)
            IpcMessage::Up { .. } | IpcMessage::Down | IpcMessage::Shutdown
                if self.node.app_mode =>
            {
                err(APP_LIFECYCLE_MESSAGE)
            }
            // rf:src/daemon/mesh/runtime.rs:1256-1260 (before the
            // already-active short-circuit)
            IpcMessage::Up { hostname: Some(h) } if !is_valid_hostname(h) => err(format!(
                "invalid hostname '{h}': use 1-63 lowercase ASCII letters, digits, or hyphens \
                 (no leading/trailing hyphen)"
            )),
            IpcMessage::Create {
                name,
                hostname,
                transport,
                ..
            } => {
                // rf:src/daemon/ipc_dispatch.rs:512-514,
                // rf:src/daemon/mesh/create_join.rs:332-336 (release builds
                // have no `tor` feature, rf:Cargo.toml:49-50)
                if transport.as_ref().is_some_and(|t| t.is_tor()) {
                    return err("Tor support requires a build with --features tor");
                }
                // Nestwork always names the network; Rayfish would generate
                // one otherwise. The fake refuses so a missing name fails.
                let Some(n) = name else {
                    return err("fake ray: Create without a name");
                };
                // rf:src/daemon/network_registry.rs:1371-1383 (a saved, not
                // active network = `Status.inactive_networks`)
                if !is_valid_hostname(n) {
                    return err(format!(
                        "invalid network name '{n}': use 1-63 lowercase ASCII letters, digits, \
                         or hyphens (no leading/trailing hyphen)"
                    ));
                }
                let live = roster.is_some_and(|r| r.networks.iter().any(|x| &x.name == n))
                    || self.node.created.contains(n);
                if live {
                    return err(format!("network '{n}' already active"));
                }
                if roster.is_some_and(|r| r.inactive_networks.iter().any(|(x, _)| x == n)) {
                    return err(format!(
                        "network name '{n}' belongs to a saved network that is not active \
                         (see `ray status`); choose another name"
                    ));
                }
                // rf:src/daemon/network_registry.rs:1405-1411
                match hostname {
                    Some(h) if !is_valid_hostname(h) => err(format!(
                        "invalid hostname '{h}': use 1-63 lowercase ASCII letters, digits, or \
                         hyphens (no leading/trailing hyphen)"
                    )),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Answer `Create`/`Up`/`Down` from the node state, like Rayfish.
    fn answer_node(&mut self, roster: Option<&FakeStatus>, req: &IpcMessage) -> Option<Reply> {
        match req {
            // rf:src/daemon/op.rs:64-72; the address is the node's own
            // identity address, one per node (rf:src/daemon/network_registry.rs:1403)
            IpcMessage::Create { name: Some(n), .. } => {
                self.node.created.push(n.clone());
                let name = n.clone();
                let key_seed = 100u8.wrapping_add(self.node.created.len() as u8);
                let my_ipv6 = ipv6(1, roster.map_or(1, |r| r.seed));
                Some(Reply::with(move || IpcMessage::Created {
                    name: name.clone(),
                    network_key: endpoint_id(key_seed),
                    my_ipv6,
                }))
            }
            // rf:src/daemon/mesh/runtime.rs:1271-1278, 1490-1493
            IpcMessage::Up { .. } => {
                let was = std::mem::replace(&mut self.node.active, true);
                Some(Reply::ok(if was { "already up" } else { "VPN up" }))
            }
            // rf:src/daemon/mesh/runtime.rs:2168-2172, 2264-2267
            IpcMessage::Down => {
                let was = std::mem::replace(&mut self.node.active, false);
                Some(Reply::ok(if was {
                    "VPN on standby (still connected to peers)"
                } else {
                    "already on standby"
                }))
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Status builders. `NodeStatus` is not `Clone`, so `FakeStatus` holds the
// clonable parts and builds a fresh one per reply.

/// A valid Rayfish endpoint id derived from `seed` (same seed, same id).
/// Generic so it fills any `EndpointId` field: `endpoint_id(3)`.
pub fn endpoint_id<T: FromStr>(seed: u8) -> T
where
    T::Err: std::fmt::Debug,
{
    endpoint_hex(seed).parse().expect("valid endpoint id")
}

/// Hex form (64 chars) of [`endpoint_id`].
pub fn endpoint_hex(seed: u8) -> String {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key();
    key.to_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

/// First 10 hex chars, as Rayfish's `fmt_short`.
pub fn short_hex(seed: u8) -> String {
    endpoint_hex(seed)[..10].to_owned()
}

/// Mesh IPv6 `fd00::<net>:<seed>` for tests.
pub fn ipv6(net: u16, seed: u8) -> Ipv6Addr {
    Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, net, seed as u16)
}

/// A peer on network 1 with no live link unless `state` is `Active`
/// (then a direct link with 12.5 ms RTT).
pub fn peer(seed: u8, hostname: Option<&str>, state: PeerState) -> PeerStatus {
    PeerStatus {
        endpoint_id: endpoint_id(seed),
        ipv6: ipv6(1, seed),
        hostname: hostname.map(str::to_owned),
        user_identity: None,
        is_own_device: false,
        incompatible: false,
        connection: (state == PeerState::Active).then(|| connection(ConnType::Direct, Some(12.5))),
        rtt_high: false,
        state,
        exit_node: false,
        exit_in_use: false,
        is_coordinator: false,
    }
}

/// A live link description for `PeerStatus::connection`.
pub fn connection(conn_type: ConnType, rtt_ms: Option<f64>) -> ConnectionInfo {
    ConnectionInfo {
        conn_type,
        remote_addr: None,
        rtt_ms,
        bytes_tx: 0,
        bytes_rx: 0,
        datagrams_tx: 0,
        datagrams_rx: 0,
        lost_packets: 0,
        quality: ConnectionQuality::Good,
        quality_issue: None,
    }
}

/// A network with these peers; our address is `fd00::<n>:1`.
pub fn network(name: &str, role: NetworkRole, peers: Vec<PeerStatus>) -> NetworkStatus {
    let key_holder = role == NetworkRole::Coordinator;
    NetworkStatus {
        name: name.to_owned(),
        role,
        // Rayfish reports the admission mode only to a key holder
        // (rf:src/daemon/mesh/diagnostics.rs:573-575, 600); GroupMode's
        // default is Restricted (rf:ray-proto/src/types.rs:28-32).
        mode: key_holder.then_some(GroupMode::Restricted),
        my_ipv6: ipv6(1, 1),
        my_hostname: Some("laptop".into()),
        network_key: None,
        member_count: peers.len() + 1,
        peers,
        pending_suggestions: 0,
        pending_requests: 0,
        aliases: Default::default(),
        ephemeral_ttl_secs: None,
        my_exit_node: None,
        exit_offering: false,
        incompatible: None,
        group: None,
        created_at: None,
    }
}

/// Mark a (coordinated) network as open: anyone with the key joins without
/// approval, and Rayfish refuses to kick on it.
pub fn open(mut net: NetworkStatus) -> NetworkStatus {
    net.mode = Some(GroupMode::Open);
    net
}

/// Mark a network as speaking another mesh protocol version.
pub fn incompatible(mut net: NetworkStatus, network: u32, ours: u32) -> NetworkStatus {
    net.incompatible = Some(MeshVersionMismatch { network, ours });
    net
}

/// Clonable recipe for a `NodeStatus`.
#[derive(Debug, Clone)]
pub struct FakeStatus {
    pub seed: u8,
    pub active: bool,
    pub daemon_version: String,
    pub networks: Vec<NetworkStatus>,
    pub pending_networks: Vec<String>,
    pub inactive_networks: Vec<(String, Option<String>)>,
}

impl FakeStatus {
    /// Active node with id `endpoint_id(seed)`, daemon 0.5.21, no networks.
    pub fn new(seed: u8) -> Self {
        Self {
            seed,
            active: true,
            daemon_version: "0.5.21".into(),
            networks: Vec::new(),
            pending_networks: Vec::new(),
            inactive_networks: Vec::new(),
        }
    }

    pub fn network(mut self, net: NetworkStatus) -> Self {
        self.networks.push(net);
        self
    }

    /// The endpoint id (hex) Rayfish would resolve `selector` to within one
    /// network's roster, as network-scoped requests (`Kick`,
    /// `FirewallSshAllow`) do: `resolve_peer_in_network`
    /// (rf:src/daemon/network_registry.rs:1767-1810). Order: strip
    /// `.<network>.ray` / `.ray`; `self`; **exact, case-sensitive hostname**
    /// naming one member; a literal mesh IPv6 or full endpoint id; then an
    /// endpoint-id prefix naming one member (rf:src/membership.rs:255-325).
    /// The fake has no aliases or paired user identities.
    pub fn resolve_in_network(&self, network: &str, selector: &str) -> Option<String> {
        // rf:src/daemon/network_registry.rs:344-353
        let selector = match selector.strip_suffix(&format!(".{network}.ray")) {
            Some(host) => host,
            None => match selector.strip_suffix(".ray") {
                Some(name) if !name.contains('.') => name,
                Some(_) => return None,
                None => selector,
            },
        };
        let net = self.networks.iter().find(|n| n.name == network)?;
        if selector == "self" {
            return Some(endpoint_hex(self.seed));
        }
        let named: Vec<&PeerStatus> = net
            .peers
            .iter()
            .filter(|p| p.hostname.as_deref() == Some(selector))
            .collect();
        match named.as_slice() {
            [one] => return Some(one.endpoint_id.to_string()),
            [] => {
                if let Ok(ip) = selector.parse::<Ipv6Addr>()
                    && let Some(p) = net.peers.iter().find(|p| p.ipv6 == ip)
                {
                    return Some(p.endpoint_id.to_string());
                }
                // A full id names a member by device id or paired user
                // identity (rf:src/membership.rs:264-268, `matches_identity`).
                if let Some(id) = parse_endpoint(selector)
                    && let Some(p) = net.peers.iter().find(|p| {
                        p.endpoint_id.to_string() == id
                            || p.user_identity.is_some_and(|u| u.to_string() == id)
                    })
                {
                    return Some(p.endpoint_id.to_string());
                }
            }
            // Ambiguous hostname: resolve_peer_exact gives up, prefix scan next.
            _ => {}
        }
        if selector.is_empty() {
            return None;
        }
        // Device or paired user identity prefix (rf:src/membership.rs:306-325).
        let hits: Vec<String> = net
            .peers
            .iter()
            .filter(|p| {
                p.endpoint_id.to_string().starts_with(selector)
                    || p.user_identity
                        .is_some_and(|u| u.to_string().starts_with(selector))
            })
            .map(|p| p.endpoint_id.to_string())
            .collect();
        match hits.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        }
    }

    /// `resolve_peer_flexible`, what `FirewallAdd` uses
    /// (rf:src/daemon/network_registry.rs:1744-1765): everything
    /// [`Resolver::Name`] takes ([`FakeStatus::resolve_peer`]: Magic DNS
    /// name, `self`, unique id prefix), then a live peer's mesh IPv6
    /// (…:1748-1752), then a literal IPv6 or full device or user identity
    /// of a roster member (…:1753-1758, rf:src/membership.rs:255-270).
    pub fn resolve_flexible(&self, selector: &str) -> Option<String> {
        if let Some(id) = self.resolve_peer(Resolver::Name, selector) {
            return Some(id);
        }
        let peers = || self.networks.iter().flat_map(|n| n.peers.iter());
        if let Ok(v6) = selector.parse::<Ipv6Addr>()
            && let Some(p) = peers().find(|p| p.ipv6 == v6)
        {
            return Some(p.endpoint_id.to_string());
        }
        let id = parse_endpoint(selector)?;
        peers()
            .find(|p| {
                p.endpoint_id.to_string() == id
                    || p.user_identity.is_some_and(|u| u.to_string() == id)
            })
            .map(|p| p.endpoint_id.to_string())
    }

    /// The Magic DNS step of `resolve_peer_name`
    /// (rf:src/daemon/network_registry.rs:1714-1738): `name` gets `.ray`
    /// appended unless it ends with it, then `resolve_name`
    /// (rf:src/dns/mod.rs:389-411) looks it up. `<host>.<network>.ray` (the
    /// last dot splits) whose network this node has: only that network,
    /// and a miss there is a miss (no fallback). Otherwise `<host>.ray`:
    /// every network, first hit (Rayfish iterates a `HashMap`, so which one
    /// is unspecified; tests must not rely on a name two networks give to
    /// different peers). Lookups are exact and case-sensitive, and the table
    /// only holds valid hostnames (rf:src/dns/mod.rs:174-177,
    /// rf:src/hostname.rs:116-125: 1-63 of `a-z0-9-`, no leading or trailing
    /// `-`), so `Desktop` never resolves by name. This node's own hostname is
    /// in Rayfish's table too (rf:src/daemon/mesh/install.rs:190-194); the
    /// fake does not model it.
    fn magic_dns(&self, name: &str) -> Option<String> {
        let stripped = name.strip_suffix(".ray").unwrap_or(name);
        let lookup = |net: &NetworkStatus, host: &str| {
            if !is_valid_hostname(host) {
                return None;
            }
            net.peers
                .iter()
                .find(|p| p.hostname.as_deref() == Some(host))
                .map(|p| p.endpoint_id.to_string())
        };
        if let Some((host, network)) = stripped.rsplit_once('.')
            && let Some(net) = self.networks.iter().find(|n| n.name == network)
        {
            return lookup(net, host);
        }
        self.networks.iter().find_map(|n| lookup(n, stripped))
    }

    /// Rayfish's `device_user_map.resolve`: the user identity a device is
    /// paired to, else the device itself (rf:src/peers/device_user_map.rs:31-36;
    /// Status reports `user_identity` only when it differs,
    /// rf:src/daemon/mesh/diagnostics.rs:632-633).
    pub fn user_of(&self, device: &str) -> String {
        self.networks
            .iter()
            .flat_map(|n| n.peers.iter())
            .find(|p| p.endpoint_id.to_string() == device)
            .and_then(|p| p.user_identity)
            .map_or_else(|| device.to_owned(), |u| u.to_string())
    }

    /// The endpoint id (hex) Rayfish would resolve `name` to, or `None`.
    /// See [`Resolver`] for the rules. `Name` is `resolve_peer_name`
    /// (rf:src/daemon/network_registry.rs:1714-1738): Magic DNS
    /// ([`FakeStatus::magic_dns`]), then `resolve_short_id_any_network`
    /// (…:1815-1838): `self`, or an endpoint-id prefix naming exactly one
    /// peer (the same peer on two networks counts once).
    pub fn resolve_peer(&self, resolver: Resolver, name: &str) -> Option<String> {
        if resolver == Resolver::Flexible {
            return self.resolve_flexible(name);
        }
        if let Some(id) = self.magic_dns(name) {
            return Some(id);
        }
        if name == "self" {
            return Some(endpoint_hex(self.seed));
        }
        let peers = || self.networks.iter().flat_map(|n| n.peers.iter());
        if !name.is_empty() {
            let mut ids: Vec<String> = peers()
                .map(|p| p.endpoint_id.to_string())
                .filter(|id| id.starts_with(name))
                .collect();
            ids.sort();
            ids.dedup();
            if let [one] = ids.as_slice() {
                return Some(one.clone());
            }
        }
        None
    }

    pub fn build(&self) -> NodeStatus {
        NodeStatus {
            endpoint_id: endpoint_id(self.seed),
            mdns_enabled: false,
            auto_update: false,
            active: self.active,
            identity: None,
            daemon_version: self.daemon_version.clone(),
            networks: self.networks.clone(),
            packets_rx: 0,
            packets_tx: 0,
            bytes_rx: 0,
            bytes_tx: 0,
            pending_files: 0,
            pending_connects: 0,
            connection_errors: Vec::new(),
            pending_networks: self.pending_networks.clone(),
            inactive_networks: self
                .inactive_networks
                .iter()
                // Rayfish reports the saved network with it
                // (rf:src/daemon/mesh/diagnostics.rs:451-463, built by
                // `saved_network_status`, :1446-1500: this machine's saved
                // name, members offline); here as [`network`] makes it, no
                // peers.
                .map(|(name, reason)| InactiveNetwork {
                    name: name.clone(),
                    reason: reason.clone(),
                    saved: Some(network(name, NetworkRole::Member, Vec::new())),
                })
                .collect(),
            lan_peers: Vec::new(),
            network_groups: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(ray: &FakeRay, msg: IpcMessage) -> Result<IpcMessage, String> {
        #[cfg(unix)]
        let stream = tokio::net::UnixStream::connect(ray.socket())
            .await
            .map_err(|e| e.to_string())?;
        #[cfg(windows)]
        let stream = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(ray.socket())
            .map_err(|e| e.to_string())?;
        let mut framed = ipc::framed(stream);
        ipc::send(&mut framed, msg)
            .await
            .map_err(|e| e.to_string())?;
        ipc::recv(&mut framed).await.map_err(|e| e.to_string())
    }

    #[test]
    fn endpoint_ids_are_valid_and_stable() {
        assert_eq!(endpoint_hex(7), endpoint_hex(7));
        assert_ne!(endpoint_hex(7), endpoint_hex(8));
        let s = FakeStatus::new(7).build();
        assert_eq!(s.endpoint_id.to_string(), endpoint_hex(7));
        assert_eq!(s.endpoint_id.fmt_short().to_string(), short_hex(7));
    }

    #[test]
    fn kind_name_is_the_variant() {
        assert_eq!(kind_name(&IpcMessage::Status), "Status");
        let ping = IpcMessage::Ping {
            peer: "x".into(),
            count: 1,
            interval_ms: 1,
        };
        assert_eq!(kind_name(&ping), "Ping");
    }

    #[tokio::test]
    async fn scripted_replies_queue_then_sticky_and_requests_recorded() {
        let ray = FakeRay::start();
        ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
        ray.once(Kind::status(), Reply::ok("first"));

        assert!(matches!(
            ask(&ray, IpcMessage::Status).await.unwrap(),
            IpcMessage::Ok { message } if message == "first"
        ));
        assert!(matches!(
            ask(&ray, IpcMessage::Status).await.unwrap(),
            IpcMessage::StatusResponse(_)
        ));
        // Unscripted kind → Error naming it.
        match ask(&ray, IpcMessage::Netcheck).await.unwrap() {
            IpcMessage::Error { message } => assert!(message.contains("Netcheck"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(ray.request_kinds(), ["Status", "Status", "Netcheck"]);
        assert_eq!(ray.connections(), 3);
        assert_eq!(ray.take_requests().len(), 3);
        assert!(ray.take_requests().is_empty());
    }

    #[tokio::test]
    async fn close_knob_closes_without_reply() {
        let ray = FakeRay::start();
        ray.on(Kind::status(), Reply::close());
        assert!(ask(&ray, IpcMessage::Status).await.is_err());
    }

    fn roster() -> FakeStatus {
        FakeStatus::new(1)
            .network(network(
                "home",
                NetworkRole::Member,
                vec![peer(2, Some("desktop"), PeerState::Active)],
            ))
            .network(network(
                "work",
                NetworkRole::Member,
                vec![
                    peer(2, Some("desktop"), PeerState::Idle),
                    peer(3, None, PeerState::Idle),
                ],
            ))
    }

    #[test]
    fn resolve_peer_follows_rayfish_rules() {
        let r = roster();
        let name = |n: &str| r.resolve_peer(Resolver::Name, n);
        assert_eq!(name("desktop"), Some(endpoint_hex(2)));
        assert_eq!(name("desktop.ray"), Some(endpoint_hex(2)));
        // Magic DNS lookups are exact: no case folding.
        assert_eq!(name("DESKTOP.ray"), None);
        assert_eq!(name("Desktop"), None);
        assert_eq!(name("self"), Some(endpoint_hex(1)));
        assert_eq!(name(&endpoint_hex(3)), Some(endpoint_hex(3)));
        assert_eq!(
            name(&short_hex(2)),
            Some(endpoint_hex(2)),
            "same peer on 2 networks"
        );
        assert_eq!(name(""), None);
        assert_eq!(name("nas"), None);
        // Rayfish's resolve_peer_name never parses an IPv6 address.
        assert_eq!(name(&ipv6(1, 2).to_string()), None);
        assert_eq!(
            r.resolve_peer(Resolver::Flexible, &ipv6(1, 2).to_string()),
            Some(endpoint_hex(2))
        );
    }

    #[test]
    fn magic_dns_forms_follow_rayfish() {
        // rf:src/dns/mod.rs:389-411: `<host>.<net>.ray` looks in that
        // network only; a network this node lacks makes it a plain (dotted,
        // so never valid) hostname.
        let mut r = roster();
        r.networks[1]
            .peers
            .push(peer(5, Some("nas"), PeerState::Idle));
        let name = |r: &FakeStatus, n: &str| r.resolve_peer(Resolver::Name, n);
        assert_eq!(name(&r, "nas.work.ray"), Some(endpoint_hex(5)));
        assert_eq!(name(&r, "nas.work"), Some(endpoint_hex(5)));
        assert_eq!(
            name(&r, "nas.home.ray"),
            None,
            "no fallback to other networks"
        );
        assert_eq!(name(&r, "nas.mars.ray"), None);
        assert_eq!(name(&r, "desktop.home.ray"), Some(endpoint_hex(2)));
        assert_eq!(name(&r, "nas.ray.ray"), None);
        // A roster name Rayfish's table refuses never resolves by name
        // (rf:src/dns/mod.rs:174-177, rf:src/hostname.rs:116-125).
        r.networks[0].peers[0].hostname = Some("Desktop".into());
        assert_eq!(name(&r, "Desktop"), None);
        assert_eq!(r.resolve_flexible("Desktop"), None);
        // `self` and ids still work; the flexible resolver adds literals.
        assert_eq!(r.resolve_flexible("self"), Some(endpoint_hex(1)));
        assert_eq!(r.resolve_flexible(&endpoint_hex(2)), Some(endpoint_hex(2)));
    }

    /// The listener fd lives on elsewhere for a while (as in a child between
    /// fork and exec): waiting returns only after the last copy is closed,
    /// and a connect is refused from then on.
    #[cfg(unix)]
    #[test]
    fn stale_socket_wait_outlasts_an_inherited_listener_fd() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let inherited = listener.try_clone().unwrap();
        drop(listener);
        // Without waiting, the socket still listens.
        assert!(std::os::unix::net::UnixStream::connect(&path).is_ok());
        let hold = Duration::from_millis(300);
        let started = std::time::Instant::now();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(hold);
            drop(inherited);
        });
        wait_until_refused(&path, Duration::from_secs(10));
        assert!(started.elapsed() >= hold, "{:?}", started.elapsed());
        let err = std::os::unix::net::UnixStream::connect(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused);
        holder.join().unwrap();
    }

    #[test]
    fn ambiguous_id_prefix_resolves_to_nothing() {
        // Find two seeds whose ids share the first hex char.
        let first = endpoint_hex(2).chars().next().unwrap();
        let other = (3..=255u8)
            .find(|s| endpoint_hex(*s).starts_with(first))
            .unwrap();
        let r = FakeStatus::new(1).network(network(
            "home",
            NetworkRole::Member,
            vec![
                peer(2, None, PeerState::Idle),
                peer(other, None, PeerState::Idle),
            ],
        ));
        assert_eq!(r.resolve_peer(Resolver::Name, &first.to_string()), None);
    }

    #[tokio::test]
    async fn fake_rejects_ping_by_ipv6_like_rayfish() {
        let ray = FakeRay::start();
        ray.on(Kind::status(), Reply::status(roster()));
        ray.on(
            Kind::ping(),
            Reply::ping("desktop", "home", vec![Some(1.0)]),
        );
        let ping = |peer: String| IpcMessage::Ping {
            peer,
            count: 1,
            interval_ms: 0,
        };
        let ip = ipv6(1, 2).to_string();
        match ask(&ray, ping(ip.clone())).await.unwrap() {
            IpcMessage::Error { message } => assert_eq!(message, format!("unknown peer '{ip}'")),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            ask(&ray, ping(endpoint_hex(2))).await.unwrap(),
            IpcMessage::PingResponse { .. }
        ));
        // The rejected request is still recorded.
        assert_eq!(ray.request_kinds(), ["Ping", "Ping"]);
    }

    #[tokio::test]
    async fn check_peer_extends_to_other_requests() {
        let ray = FakeRay::start();
        ray.set_roster(roster());
        let exit = |peer: &str| IpcMessage::ExitNodeAllow {
            network: "home".into(),
            peer: peer.into(),
            allow: true,
        };
        let k = Kind::of(&exit(""));
        assert_eq!(k.name(), "ExitNodeAllow");
        ray.on(k.clone(), Reply::ok("allowed"));
        ray.check_peer(k, Resolver::Flexible, |m| match m {
            IpcMessage::ExitNodeAllow { peer, .. } => Some(peer),
            _ => None,
        });
        assert!(matches!(
            ask(&ray, exit("nas")).await.unwrap(),
            IpcMessage::Error { .. }
        ));
        assert!(matches!(
            ask(&ray, exit(&ipv6(1, 3).to_string())).await.unwrap(),
            IpcMessage::Ok { .. }
        ));
    }

    fn kick(network: &str, peer: &str) -> IpcMessage {
        IpcMessage::Kick {
            network: network.into(),
            peer: peer.into(),
            confirm: false,
        }
    }

    async fn error_of(ray: &FakeRay, msg: IpcMessage) -> String {
        match ask(ray, msg).await.unwrap() {
            IpcMessage::Error { message } => message,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn kick_resolves_within_the_network_like_rayfish() {
        let ray = FakeRay::start();
        let mut r = roster();
        r.networks[0].role = NetworkRole::Coordinator;
        r.networks[0].peers.push({
            let mut b = peer(4, Some("boss"), PeerState::Idle);
            b.is_coordinator = true;
            b
        });
        ray.set_roster(r);
        // Seed 3 is only on "work": not resolvable in "home".
        assert_eq!(
            error_of(&ray, kick("home", &endpoint_hex(3))).await,
            format!("could not resolve peer '{}'", endpoint_hex(3))
        );
        assert_eq!(
            error_of(&ray, kick("home", "boss")).await,
            "'boss' is a coordinator (holds the network key); kicking can't remove its \
             access. Revoke the key instead."
        );
        assert_eq!(
            error_of(&ray, kick("work", "desktop")).await,
            "only a coordinator (network key holder) can kick a member"
        );
        assert_eq!(
            error_of(&ray, kick("lab", "desktop")).await,
            "network 'lab' not found"
        );
        assert_eq!(
            error_of(&ray, kick("home", "self")).await,
            "cannot kick yourself — use `ray leave` or `ray nuke`"
        );
        assert!(matches!(
            ask(&ray, kick("home", "desktop.home.ray")).await.unwrap(),
            IpcMessage::Ok { message } if message == "kicked 'desktop' from 'home'"
        ));
    }

    #[tokio::test]
    async fn kick_on_open_network_is_refused_like_rayfish() {
        let ray = FakeRay::start();
        let mut r = roster();
        r.networks[0] = open(network(
            "home",
            NetworkRole::Coordinator,
            r.networks[0].peers.clone(),
        ));
        ray.set_roster(r);
        assert_eq!(
            error_of(&ray, kick("home", "desktop")).await,
            "'home' is an open network — a kicked peer can re-join immediately. \
             Kicking only takes effect on a closed network."
        );
        // Builders: key holders see the mode (Restricted by default), members not.
        assert_eq!(
            network("x", NetworkRole::Coordinator, vec![]).mode,
            Some(GroupMode::Restricted)
        );
        assert_eq!(network("x", NetworkRole::Member, vec![]).mode, None);
    }

    #[tokio::test]
    async fn non_operator_is_refused_changes_but_not_reads() {
        let ray = FakeRay::start();
        ray.set_roster(roster());
        ray.on(Kind::status(), Reply::status(roster()));
        ray.set_auth(Auth::NotOperator);
        assert_eq!(
            error_of(&ray, kick("home", "desktop")).await,
            NOT_OPERATOR_MESSAGE
        );
        assert!(matches!(
            ask(&ray, IpcMessage::Status).await.unwrap(),
            IpcMessage::StatusResponse(_)
        ));
        assert!(matches!(
            ask(&ray, IpcMessage::FirewallSshShow).await.unwrap(),
            IpcMessage::FirewallSshState { .. }
        ));
        ray.set_auth(Auth::AppOtherUser);
        assert_eq!(
            error_of(
                &ray,
                IpcMessage::InviteList {
                    network: "home".into()
                }
            )
            .await,
            APP_MODE_MESSAGE
        );
    }

    #[tokio::test]
    async fn repeated_revoke_answers_ok_like_rayfish() {
        let ray = FakeRay::start();
        let mut r = roster();
        r.networks[0].role = NetworkRole::Coordinator;
        ray.set_roster(r);
        ray.add_invite("home", FakeInvite::pending("a1b2c3d4"));
        ray.add_invite("home", FakeInvite::pending("a1ffffff"));
        let revoke = |id: &str| IpcMessage::InviteRevoke {
            network: "home".into(),
            id: id.into(),
        };
        assert_eq!(
            error_of(&ray, revoke("a1")).await,
            "ambiguous invite id 'a1'"
        );
        for _ in 0..2 {
            assert!(matches!(
                ask(&ray, revoke("a1b2")).await.unwrap(),
                IpcMessage::Ok { message } if message == "revoked invite 'a1b2'"
            ));
        }
        assert_eq!(
            error_of(&ray, revoke("zz")).await,
            "no invite matching 'zz'"
        );
    }

    #[test]
    fn pending_selector_prefers_exact_hostname() {
        let mut st = FakeState::default();
        st.pending.insert(
            "home".into(),
            vec![
                FakePending {
                    seed: 5,
                    hostname: None,
                    denied: false,
                },
                FakePending {
                    seed: 7,
                    hostname: Some(short_hex(5)),
                    denied: false,
                },
            ],
        );
        // Rayfish picks the request *named* like seed 5's id: seed 7.
        assert_eq!(st.pending_match("home", &short_hex(5)), Ok(Some(7)));
        assert_eq!(st.pending_match("home", &short_hex(7)), Ok(Some(7)));
        assert_eq!(st.pending_match("home", "zz"), Ok(None));
    }

    #[test]
    fn kinds_compare_by_variant_not_fields() {
        let a = Kind::of(&IpcMessage::Ping {
            peer: "x".into(),
            count: 9,
            interval_ms: 9,
        });
        assert_eq!(a, Kind::ping());
        assert_ne!(a, Kind::status());
        assert_eq!(Kind::status().name(), "Status");
    }

    #[cfg(unix)]
    #[test]
    fn stale_socket_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let path = stale_socket(dir.path());
        assert!(path.exists());
        let err = std::os::unix::net::UnixStream::connect(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused);
    }

    /// Windows twin: nobody serves the stale pipe (Rayfish's "not running":
    /// ERROR_FILE_NOT_FOUND, rf:ray-proto/src/ipc.rs:1984).
    #[cfg(windows)]
    #[tokio::test]
    async fn stale_socket_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let path = stale_socket(dir.path());
        let err = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&path)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(2), "{err}");
    }

    /// The fake claims its pipe name like Rayfish (first instance): a second
    /// server on the same name fails instead of sharing its clients, and
    /// every connection gets its own instance.
    #[cfg(windows)]
    #[tokio::test]
    async fn pipe_name_is_claimed_and_serves_many_connections() {
        let ray = FakeRay::start();
        let squat = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(ray.socket());
        assert!(squat.is_err(), "a second first instance was created");
        assert!(
            ray.socket()
                .to_str()
                .unwrap()
                .starts_with(r"\\.\pipe\nestwork-fake-ray-")
        );
        ray.on(Kind::status(), Reply::status(FakeStatus::new(1)));
        ray.on(Kind::of(&IpcMessage::Netcheck), Reply::hang());
        // A hung connection keeps its instance; the next client gets a new one.
        let hung = ask(&ray, IpcMessage::Netcheck);
        tokio::pin!(hung);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut hung)
                .await
                .is_err()
        );
        for _ in 0..4 {
            let reply = ask(&ray, IpcMessage::Status).await.unwrap();
            assert!(matches!(reply, IpcMessage::StatusResponse(_)));
        }
        assert_eq!(ray.connections(), 5);
    }

    /// The busy pipe answers every open with ERROR_PIPE_BUSY
    /// (rf:ray-proto/src/ipc.rs:1983).
    #[cfg(windows)]
    #[tokio::test]
    async fn busy_pipe_is_busy() {
        let busy = BusyPipe::new();
        let err = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(busy.name())
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(231), "{err}");
    }

    fn fw_add(port: Option<&str>, peer: Option<&str>, network: Option<&str>) -> IpcMessage {
        IpcMessage::FirewallAdd {
            direction: Direction::In,
            action: FwAction::Allow,
            protocol: Protocol::Tcp,
            port: port.map(str::to_owned),
            peer: peer.map(str::to_owned),
            network: network.map(str::to_owned),
        }
    }

    fn ok_of(r: IpcMessage) -> String {
        match r {
            IpcMessage::Ok { message } => message,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn firewall_add_checks_ports_and_peers_like_rayfish() {
        let ray = FakeRay::start();
        ray.set_roster(roster());
        for (spec, want) in [
            ("http", "invalid port number"),
            ("70000", "invalid port number"),
            ("x-80", "invalid start port"),
            ("80-y", "invalid end port"),
            ("90-80", "start port (90) must be <= end port (80)"),
            (" , ", "no valid port given"),
        ] {
            assert_eq!(error_of(&ray, fw_add(Some(spec), None, None)).await, want);
        }
        assert_eq!(
            error_of(&ray, fw_add(Some("22"), Some("nobody"), None)).await,
            "unknown peer 'nobody' (try a hostname, mesh IP, short id, or identity)"
        );
        // Comma list: one rule per item, each inserted first.
        let r = ask(&ray, fw_add(Some("80,443"), Some("desktop"), Some("home"))).await;
        assert_eq!(ok_of(r.unwrap()), "2 rules added");
        let r = ask(&ray, fw_add(Some("22"), None, Some("elsewhere"))).await;
        assert_eq!(
            ok_of(r.unwrap()),
            "1 rule added (note: not currently on network 'elsewhere')"
        );
        let ports: Vec<(String, String, String)> = ray
            .firewall_rules()
            .into_iter()
            .map(|v| (v.port, v.peer, v.network))
            .collect();
        assert_eq!(
            ports,
            [
                ("22".into(), "any".into(), "elsewhere".into()),
                ("443".into(), short_hex(2), "home".into()),
                ("80".into(), short_hex(2), "home".into()),
                ("*".into(), "any".into(), "any".into()),
            ]
        );
        // Same selector, other action: replaces, moves to the front.
        let deny = IpcMessage::FirewallAdd {
            direction: Direction::In,
            action: FwAction::Deny,
            protocol: Protocol::Tcp,
            port: Some("80".into()),
            peer: Some(endpoint_hex(2)),
            network: Some("home".into()),
        };
        ok_of(ask(&ray, deny).await.unwrap());
        let rules = ray.firewall_rules();
        assert_eq!(rules.len(), 4);
        assert_eq!(
            (rules[0].action, rules[0].port.as_str()),
            (FwAction::Deny, "80")
        );
    }

    #[tokio::test]
    async fn firewall_add_resolves_peers_flexibly_and_maps_inbound_to_user() {
        let mut r = roster();
        r.networks[1].peers[1].user_identity = Some(endpoint_id(9));
        let ray = FakeRay::start();
        ray.set_roster(r.clone());
        // Name on any network, short id, mesh IPv6, user identity.
        assert_eq!(r.resolve_flexible("desktop.ray"), Some(endpoint_hex(2)));
        assert_eq!(r.resolve_flexible(&short_hex(3)), Some(endpoint_hex(3)));
        assert_eq!(
            r.resolve_flexible(&ipv6(1, 3).to_string()),
            Some(endpoint_hex(3))
        );
        assert_eq!(r.resolve_flexible(&endpoint_hex(9)), Some(endpoint_hex(3)));
        assert_eq!(r.resolve_flexible(&endpoint_hex(8)), None);
        // Inbound keeps the user identity, outbound the device.
        ok_of(
            ask(&ray, fw_add(Some("22"), Some(&short_hex(3)), None))
                .await
                .unwrap(),
        );
        assert_eq!(ray.firewall_rules()[0].peer, short_hex(9));
        let out = IpcMessage::FirewallAdd {
            direction: Direction::Out,
            action: FwAction::Allow,
            protocol: Protocol::Tcp,
            port: Some("22".into()),
            peer: Some(short_hex(3)),
            network: None,
        };
        ok_of(ask(&ray, out).await.unwrap());
        assert_eq!(ray.firewall_rules()[0].peer, short_hex(3));
    }

    #[tokio::test]
    async fn firewall_remove_and_show_like_rayfish() {
        let ray = FakeRay::start();
        ray.set_roster(roster());
        match ask(&ray, IpcMessage::FirewallShow).await.unwrap() {
            IpcMessage::FirewallState {
                default_inbound,
                default_outbound,
                reject,
                disabled,
                rules,
            } => {
                assert_eq!(default_inbound, FwAction::Deny);
                assert_eq!(default_outbound, FwAction::Allow);
                assert!(!reject && !disabled);
                assert_eq!(rules.len(), 1);
                assert_eq!(rules[0].protocol, Protocol::Icmp);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            error_of(&ray, IpcMessage::FirewallRemove { index: 1 }).await,
            "index 1 out of range (have 1 rules)"
        );
        let r = ask(&ray, IpcMessage::FirewallRemove { index: 0 }).await;
        assert_eq!(ok_of(r.unwrap()), "rule removed");
        assert!(ray.firewall_rules().is_empty());
        // Show is an open read; Add and Remove need the operator.
        ray.set_auth(Auth::NotOperator);
        assert!(matches!(
            ask(&ray, IpcMessage::FirewallShow).await.unwrap(),
            IpcMessage::FirewallState { .. }
        ));
        assert_eq!(
            error_of(&ray, fw_add(Some("22"), None, None)).await,
            NOT_OPERATOR_MESSAGE
        );
        assert_eq!(
            error_of(&ray, IpcMessage::FirewallRemove { index: 0 }).await,
            NOT_OPERATOR_MESSAGE
        );
    }

    /// `FirewallAdd` of the open rule (no port, no peer, a network) and
    /// `add_rule` give the same rule and the same view.
    #[tokio::test]
    async fn open_rule_from_firewall_add_matches_add_rule() {
        let ray = FakeRay::start();
        ray.set_roster(roster());
        let add = || IpcMessage::FirewallAdd {
            direction: Direction::In,
            action: FwAction::Allow,
            protocol: Protocol::Any,
            port: None,
            peer: None,
            network: Some("home".into()),
        };
        assert_eq!(ok_of(ask(&ray, add()).await.unwrap()), "1 rule added");
        let sent = ray.firewall_rules();
        let view = |r: &FirewallRuleView| {
            (
                r.direction,
                r.action,
                r.protocol,
                r.port.clone(),
                r.peer.clone(),
                r.network.clone(),
                r.suggested_by.clone(),
            )
        };
        let want = (
            Direction::In,
            FwAction::Allow,
            Protocol::Any,
            "*".to_owned(),
            "any".to_owned(),
            "home".to_owned(),
            None,
        );
        assert_eq!(view(&sent[0]), want);
        // Same selector again: replaced in place of a duplicate
        // (rf:src/daemon/mesh/firewall.rs:98-99).
        ask(&ray, add()).await.unwrap();
        assert_eq!(ray.firewall_rules().len(), 2, "open rule + seeded ICMP");

        let seeded = FakeRay::start();
        seeded.add_rule(FakeRule::open("home"));
        assert_eq!(view(&seeded.firewall_rules()[0]), want);
        assert_eq!(seeded.firewall_rules()[1].protocol, Protocol::Icmp);

        // A network this node is not on: Rayfish keeps the rule and says so
        // (rf:src/daemon/mesh/firewall.rs:69-77, 104-108).
        let left = IpcMessage::FirewallAdd {
            direction: Direction::In,
            action: FwAction::Allow,
            protocol: Protocol::Any,
            port: None,
            peer: None,
            network: Some("gone".into()),
        };
        assert_eq!(
            ok_of(ask(&ray, left).await.unwrap()),
            "1 rule added (note: not currently on network 'gone')"
        );
        assert_eq!(ray.firewall_rules()[0].network, "gone");
    }

    #[test]
    fn add_rule_places_and_shows_like_rayfish() {
        let ray = FakeRay::start();
        ray.add_rule(FakeRule::open("home").ports(0, u16::MAX))
            .add_rule(
                FakeRule::new(Direction::In, FwAction::Deny, Protocol::Tcp)
                    .ports(22, 22)
                    .peer(&endpoint_hex(7)),
            )
            .add_rule(FakeRule::open("lab").suggested_by("lab"))
            .add_rule(
                FakeRule::new(Direction::In, FwAction::Allow, Protocol::Tcp)
                    .ports(8000, 9000)
                    .network("lab")
                    .suggested_by("lab"),
            );
        let shown: Vec<String> = ray
            .firewall_rules()
            .iter()
            .map(|r| {
                format!(
                    "{} {} {} {} {} {} {:?}",
                    r.direction, r.action, r.protocol, r.port, r.peer, r.network, r.suggested_by
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                // Local rules go first, newest first.
                format!("in deny tcp 22 {} any None", short_hex(7)),
                "in allow any 0-65535 any home None".to_owned(),
                "in allow icmp * any any None".to_owned(),
                // Suggested rules are appended.
                "in allow any * any lab Some(\"lab\")".to_owned(),
                "in allow tcp 8000-9000 any lab Some(\"lab\")".to_owned(),
            ]
        );
        // Port `0-65535` and no port are different selectors: both stay.
        ray.add_rule(FakeRule::new(Direction::In, FwAction::Deny, Protocol::Any).network("home"));
        assert_eq!(ray.firewall_rules().len(), 6);
        ray.add_rule(FakeRule::open("home"));
        let rules = ray.firewall_rules();
        // Same selector, other action: the deny-all is replaced.
        assert_eq!(rules.len(), 6, "deny-all on home replaced by the open rule");
        assert_eq!(
            (rules[0].action, rules[0].port.as_str()),
            (FwAction::Allow, "*")
        );
    }

    #[test]
    #[should_panic(expected = "start port (9) must be <= end port (8)")]
    fn add_rule_refuses_a_backwards_range() {
        FakeRay::start().add_rule(FakeRule::open("home").ports(9, 8));
    }

    #[test]
    #[should_panic(expected = "full id (64 hex)")]
    fn add_rule_refuses_a_short_peer() {
        FakeRay::start().add_rule(FakeRule::open("home").peer("desktop"));
    }

    #[test]
    #[should_panic(expected = "scoped to the network that suggested it")]
    fn add_rule_refuses_a_suggestion_for_another_network() {
        FakeRay::start().add_rule(FakeRule::open("home").suggested_by("lab"));
    }

    #[test]
    #[should_panic(expected = "suggested icmp/any rules have no port")]
    fn add_rule_refuses_a_suggested_any_rule_with_a_port() {
        FakeRay::start().add_rule(FakeRule::open("lab").ports(0, 10).suggested_by("lab"));
    }

    // -- S-M1 --------------------------------------------------------------

    fn create(name: Option<&str>, hostname: Option<&str>) -> IpcMessage {
        IpcMessage::Create {
            mode: GroupMode::Restricted,
            name: name.map(str::to_owned),
            hostname: hostname.map(str::to_owned),
            transport: None,
        }
    }

    #[tokio::test]
    async fn create_checks_names_like_rayfish() {
        let ray = FakeRay::start();
        let mut roster = FakeStatus::new(1).network(network("home", NetworkRole::Member, vec![]));
        roster.inactive_networks = vec![("old".into(), None)];
        ray.set_roster(roster);

        for bad in ["Home", "-a", "a b", ""] {
            assert_eq!(
                error_of(&ray, create(Some(bad), None)).await,
                format!(
                    "invalid network name '{bad}': use 1-63 lowercase ASCII letters, digits, \
                     or hyphens (no leading/trailing hyphen)"
                )
            );
        }
        assert_eq!(
            error_of(&ray, create(Some("home"), None)).await,
            "network 'home' already active"
        );
        assert!(
            error_of(&ray, create(Some("old"), None))
                .await
                .starts_with("network name 'old' belongs to a saved network that is not active")
        );
        assert!(
            error_of(&ray, create(Some("lab"), Some("Mbp")))
                .await
                .starts_with("invalid hostname 'Mbp'")
        );
        let tor = IpcMessage::Create {
            mode: GroupMode::Restricted,
            name: Some("lab".into()),
            hostname: None,
            transport: Some(ray_proto::TransportMode::Tor),
        };
        assert_eq!(
            error_of(&ray, tor).await,
            "Tor support requires a build with --features tor"
        );

        match ask(&ray, create(Some("lab"), Some("mbp"))).await.unwrap() {
            IpcMessage::Created { name, my_ipv6, .. } => {
                assert_eq!(name, "lab");
                assert_eq!(my_ipv6, ipv6(1, 1));
            }
            other => panic!("{other:?}"),
        }
        // Live from then on.
        assert_eq!(
            error_of(&ray, create(Some("lab"), None)).await,
            "network 'lab' already active"
        );
        assert_eq!(ray.created_networks(), ["lab"]);
    }

    fn join(hostname: Option<&str>) -> IpcMessage {
        IpcMessage::Join {
            network_key: endpoint_hex(200),
            name: None,
            hostname: hostname.map(str::to_owned),
            transport: None,
            invite: Some(vec![9; ray_proto::invite::SECRET_LEN]),
            coordinator: Some(endpoint_id(7)),
            auto_accept_firewall: false,
            auto_accept_files: false,
        }
    }

    #[tokio::test]
    async fn join_checks_hostname_like_rayfish() {
        let ray = FakeRay::start();
        ray.on(Kind::of(&join(None)), Reply::joined("office", ipv6(9, 1)));
        for bad in ["Laptop", "-a", "a.b", ""] {
            assert_eq!(
                error_of(&ray, join(Some(bad))).await,
                format!(
                    "invalid hostname '{bad}': use 1-63 lowercase ASCII letters, digits, or \
                     hyphens (no leading/trailing hyphen)"
                )
            );
        }
        for good in [None, Some("laptop-2")] {
            assert!(matches!(
                ask(&ray, join(good)).await.unwrap(),
                IpcMessage::Joined { .. }
            ));
        }
    }

    #[tokio::test]
    async fn up_down_answer_like_rayfish_and_app_mode_refuses() {
        let ray = FakeRay::start();
        let up = || IpcMessage::Up { hostname: None };
        assert_eq!(ok_of(ask(&ray, up()).await.unwrap()), "already up");
        assert_eq!(
            ok_of(ask(&ray, IpcMessage::Down).await.unwrap()),
            "VPN on standby (still connected to peers)"
        );
        assert!(!ray.is_active());
        assert_eq!(
            ok_of(ask(&ray, IpcMessage::Down).await.unwrap()),
            "already on standby"
        );
        assert_eq!(ok_of(ask(&ray, up()).await.unwrap()), "VPN up");
        assert!(ray.is_active());

        ray.set_app_mode(true);
        assert_eq!(error_of(&ray, up()).await, APP_LIFECYCLE_MESSAGE);
        assert_eq!(
            error_of(&ray, IpcMessage::Down).await,
            APP_LIFECYCLE_MESSAGE
        );
        assert!(ray.is_active(), "refused requests change nothing");
        // The caller check comes first (rf:src/daemon/mesh/bootstrap.rs:1579).
        ray.set_auth(Auth::AppOtherUser);
        assert_eq!(error_of(&ray, IpcMessage::Down).await, APP_MODE_MESSAGE);
        // Create is not a lifecycle request: the app takes it.
        ray.set_auth(Auth::Operator);
        assert!(matches!(
            ask(&ray, create(Some("lab"), None)).await.unwrap(),
            IpcMessage::Created { .. }
        ));
    }

    // -- C-1: admin grants ----------------------------------------------

    fn admin_add(network: &str, who: &str) -> IpcMessage {
        IpcMessage::AdminAdd {
            network: network.into(),
            identity: who.into(),
        }
    }

    fn admin_cancel(network: &str, who: &str) -> IpcMessage {
        IpcMessage::AdminCancel {
            network: network.into(),
            identity: who.into(),
        }
    }

    fn admin_list(network: &str) -> IpcMessage {
        IpcMessage::AdminList {
            network: network.into(),
        }
    }

    async fn admin_ok(ray: &FakeRay, msg: IpcMessage) -> String {
        match ask(ray, msg).await.unwrap() {
            IpcMessage::Ok { message } => message,
            other => panic!("{other:?}"),
        }
    }

    /// Coordinator of "home" (desktop online, seed 3 offline and nameless),
    /// member of "work".
    fn admin_roster() -> FakeStatus {
        let mut r = roster();
        r.networks[0].role = NetworkRole::Coordinator;
        r.networks[0].peers.push(peer(3, None, PeerState::Idle));
        r
    }

    #[tokio::test]
    async fn admin_messages_need_the_operator_list_included() {
        let ray = FakeRay::start();
        ray.set_roster(admin_roster());
        ray.set_auth(Auth::NotOperator);
        for msg in [
            admin_add("home", "desktop"),
            admin_cancel("home", "desktop"),
            admin_list("home"),
        ] {
            assert_eq!(error_of(&ray, msg).await, NOT_OPERATOR_MESSAGE);
        }
        assert_eq!(ray.admins("home"), FakeAdmins::default());
    }

    #[tokio::test]
    async fn admin_add_checks_like_rayfish() {
        let ray = FakeRay::start();
        ray.set_roster(admin_roster());
        // rf:src/daemon/mesh/admin.rs:213-225
        assert_eq!(
            error_of(&ray, admin_add("school", "desktop")).await,
            "network 'school' not active"
        );
        assert_eq!(
            error_of(&ray, admin_add("work", "desktop")).await,
            "only a coordinator (network key holder) can grant admin"
        );
        // rf:src/daemon/mesh/admin.rs:191
        assert_eq!(
            error_of(&ray, admin_add("home", "nobody")).await,
            "could not resolve member 'nobody' on 'home'"
        );
        // rf:src/daemon/mesh/admin.rs:232-236
        assert_eq!(
            admin_ok(&ray, admin_add("home", "laptop")).await,
            "this device is already a coordinator on 'home'"
        );
        assert_eq!(ray.admins("home"), FakeAdmins::default());
    }

    #[tokio::test]
    async fn admin_add_delivers_online_queues_offline_cancel_and_list() {
        let ray = FakeRay::start();
        ray.set_roster(admin_roster());
        let (s2, s3) = (short_hex(2), short_hex(3));
        assert_eq!(
            admin_ok(&ray, admin_add("home", &ipv6(1, 2).to_string())).await,
            format!("granted network key to desktop ({s2})")
        );
        assert_eq!(
            admin_ok(&ray, admin_add("home", &s3)).await,
            format!("queued admin grant for {s3} on 'home' (will deliver when connected)")
        );
        assert_eq!(
            admin_ok(&ray, admin_add("home", &endpoint_hex(3))).await,
            format!(
                "admin grant for {s3} on 'home' is already queued (will deliver when connected)"
            )
        );
        match ask(&ray, admin_list("home")).await.unwrap() {
            IpcMessage::AdminListResponse { admins } => {
                let rows: Vec<(String, bool, bool, Option<String>)> = admins
                    .into_iter()
                    .map(|a| (a.short_id, a.self_node, a.pending, a.hostname))
                    .collect();
                assert_eq!(
                    rows,
                    vec![
                        (short_hex(1), true, false, Some("laptop".into())),
                        (s2.clone(), false, false, Some("desktop".into())),
                        (s3.clone(), false, true, None),
                    ]
                );
            }
            other => panic!("{other:?}"),
        }
        // rf:src/daemon/mesh/admin.rs:384-395
        assert_eq!(
            error_of(&ray, admin_cancel("home", "desktop")).await,
            format!(
                "desktop ({s2}) has already been granted the network key on 'home' (cannot be cancelled)"
            )
        );
        assert_eq!(
            admin_ok(&ray, admin_cancel("home", &s3)).await,
            format!("cancelled queued admin grant for {s3} on 'home'")
        );
        assert_eq!(
            error_of(&ray, admin_cancel("home", &s3)).await,
            format!("no queued admin grant for {s3} on 'home'")
        );
        assert_eq!(
            error_of(&ray, admin_cancel("work", "desktop")).await,
            "only a coordinator (network key holder) can cancel a queued admin grant"
        );
        // A member has no list (rf:src/daemon/mesh/admin.rs:803-807).
        assert_eq!(
            error_of(&ray, admin_list("work")).await,
            "network 'work' not found or not a coordinator"
        );
    }
}
