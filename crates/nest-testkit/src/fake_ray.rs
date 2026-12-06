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

use std::collections::{HashMap, VecDeque};
use std::mem::Discriminant;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use ray_proto::ipc::{
    self, ConnType, ConnectionInfo, ConnectionQuality, InactiveNetwork, IpcMessage,
    MeshVersionMismatch, NetworkRole, NetworkStatus, NodeStatus, PeerState, PeerStatus,
};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;

/// The `ray_proto` types tests usually need, so test crates (e.g. nest-cli)
/// need no `ray-proto` dependency of their own.
pub use ray_proto::ipc::{
    ConnType as RayConnType, IpcMessage as RayMessage, NetworkRole as RayRole,
    NetworkStatus as RayNetwork, PeerState as RayPeerState, PeerStatus as RayPeer,
};
use tokio::sync::oneshot;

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
    /// `resolve_peer_name` (used by `Ping`): `<hostname>` or `<hostname>.ray`
    /// via Magic DNS (first network that has it), `self`, or an endpoint-id
    /// prefix that names exactly one peer. **No IPv6 addresses.**
    Name,
    /// `resolve_peer_flexible` (firewall `--peer`): everything `Name` takes,
    /// plus a mesh IPv6 of a roster peer.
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
    /// Set by [`Reply::status`]: becomes the roster peer names resolve against.
    roster: Option<FakeStatus>,
}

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

    fn new(action: Action) -> Self {
        Self {
            action,
            delay: Duration::ZERO,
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
    _dir: TempDir,
    socket: PathBuf,
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// How long the fake waits for a request after a client connects.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

impl FakeRay {
    /// Bind a socket in a fresh temp dir and start serving. Panics on setup
    /// failure (test helper).
    pub fn start() -> Self {
        // Short prefix: Unix socket paths are limited to ~104 bytes on macOS.
        let dir = tempfile::Builder::new()
            .prefix("nwray")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("ray.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind fake ray");
        listener.set_nonblocking(true).expect("nonblocking");

        let shared = Arc::new(Shared::default());
        let (stop, stopped) = oneshot::channel();
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("fake-ray".into())
                .spawn(move || serve(listener, shared, stopped))
                .expect("spawn fake ray")
        };
        Self {
            _dir: dir,
            socket,
            shared,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// Path to point `NEST_RAY_SOCKET` / `RayClient::new` at.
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

fn serve(
    listener: std::os::unix::net::UnixListener,
    shared: Arc<Shared>,
    mut stopped: oneshot::Receiver<()>,
) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fake ray runtime");
    rt.block_on(async move {
        let listener = tokio::net::UnixListener::from_std(listener).expect("tokio listener");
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
    });
    // Dropping the runtime cancels hung connection tasks.
    rt.shutdown_timeout(Duration::from_millis(100));
}

async fn handle(stream: tokio::net::UnixStream, shared: Arc<Shared>) {
    let mut framed = ipc::framed(stream);
    let request = match tokio::time::timeout(READ_TIMEOUT, ipc::recv(&mut framed)).await {
        Ok(Ok(msg)) => msg,
        // Undecodable request: answer like the real daemon does.
        Ok(Err(_)) => {
            let _ = ipc::send(
                &mut framed,
                IpcMessage::Error {
                    message: "fake ray: cannot decode request".into(),
                },
            )
            .await;
            return;
        }
        Err(_) => return,
    };
    let reply = {
        let mut script = shared.script.lock().unwrap();
        match script.reject_peer(&request) {
            Some(rejected) => Some(rejected),
            None => script.next(&std::mem::discriminant(&request)),
        }
    };
    let kind = kind_name(&request);
    shared.requests.lock().unwrap().push(request);
    let reply =
        reply.unwrap_or_else(|| Reply::error(format!("fake ray: no reply scripted for {kind}")));

    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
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

/// A socket file nobody listens on (connect gets `ConnectionRefused`), in `dir`.
pub fn stale_socket(dir: &Path) -> PathBuf {
    let path = dir.join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).expect("bind stale socket"));
    path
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
    NetworkStatus {
        name: name.to_owned(),
        role,
        mode: None,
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

    /// The endpoint id (hex) Rayfish would resolve `name` to, or `None`.
    /// See [`Resolver`] for the rules.
    pub fn resolve_peer(&self, resolver: Resolver, name: &str) -> Option<String> {
        if name == "self" {
            return Some(endpoint_hex(self.seed));
        }
        let peers = || self.networks.iter().flat_map(|n| n.peers.iter());
        // Magic DNS: `<host>.ray` (suffix optional); the first match wins.
        let host = name.strip_suffix(".ray").unwrap_or(name);
        if !host.is_empty()
            && let Some(p) = peers().find(|p| {
                p.hostname
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(host))
            })
        {
            return Some(p.endpoint_id.to_string());
        }
        // Endpoint-id prefix naming exactly one peer (same peer on two
        // networks counts once).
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
        if resolver == Resolver::Flexible
            && let Ok(ip) = name.parse::<Ipv6Addr>()
            && let Some(p) = peers().find(|p| p.ipv6 == ip)
        {
            return Some(p.endpoint_id.to_string());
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
                .map(|(name, reason)| InactiveNetwork {
                    name: name.clone(),
                    reason: reason.clone(),
                    saved: None,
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
        let stream = tokio::net::UnixStream::connect(ray.socket())
            .await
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
        assert_eq!(name("DESKTOP.ray"), Some(endpoint_hex(2)));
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
        let kick = |peer: &str| IpcMessage::Kick {
            network: "home".into(),
            peer: peer.into(),
            confirm: false,
        };
        let k = Kind::of(&kick(""));
        assert_eq!(k.name(), "Kick");
        ray.on(k.clone(), Reply::ok("kicked"));
        ray.check_peer(k, Resolver::Flexible, |m| match m {
            IpcMessage::Kick { peer, .. } => Some(peer),
            _ => None,
        });
        assert!(matches!(
            ask(&ray, kick("nas")).await.unwrap(),
            IpcMessage::Error { .. }
        ));
        assert!(matches!(
            ask(&ray, kick(&ipv6(1, 3).to_string())).await.unwrap(),
            IpcMessage::Ok { .. }
        ));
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

    #[test]
    fn stale_socket_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let path = stale_socket(dir.path());
        assert!(path.exists());
        let err = std::os::unix::net::UnixStream::connect(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused);
    }
}
