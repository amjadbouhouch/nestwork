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
//! ray.on(Kind::Status, Reply::status(status));            // every Status
//! ray.once(Kind::Ping, Reply::error("unknown peer 'x'")); // next Ping only
//! ray.on(Kind::Other("Netcheck"), Reply::hang().delay(Duration::from_secs(1)));
//! // ... point the code under test at ray.socket() ...
//! let sent = ray.take_requests(); // every decoded request, in arrival order
//! ```
//!
//! The daemon runs on its own thread and runtime, so it works from sync and
//! async tests alike. Dropping it stops the thread and deletes the socket.
//! Requests with no script get `Error{"fake ray: no reply scripted for X"}`.

use std::collections::{HashMap, VecDeque};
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

/// Which request a script entry answers. `Other` takes the `IpcMessage`
/// variant name (e.g. `"InviteCreate"`), so S2+ can script any request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Status,
    Ping,
    Other(&'static str),
}

impl Kind {
    fn name(&self) -> &'static str {
        match self {
            Kind::Status => "Status",
            Kind::Ping => "Ping",
            Kind::Other(n) => n,
        }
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
}

impl Reply {
    /// Reply with whatever `make` builds (called once per request, since
    /// `IpcMessage` is not `Clone`).
    pub fn with(make: impl Fn() -> IpcMessage + Send + Sync + 'static) -> Self {
        Self::new(Action::Send(Arc::new(make)))
    }

    /// `StatusResponse` built from `status` on every request.
    pub fn status(status: FakeStatus) -> Self {
        Self::with(move || IpcMessage::StatusResponse(status.build()))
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
        }
    }
}

#[derive(Default)]
struct Script {
    sticky: HashMap<&'static str, Reply>,
    queued: HashMap<&'static str, VecDeque<Reply>>,
}

impl Script {
    fn next(&mut self, kind: &str) -> Option<Reply> {
        if let Some(r) = self.queued.get_mut(kind).and_then(VecDeque::pop_front) {
            return Some(r);
        }
        self.sticky.get(kind).cloned()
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
        self.shared
            .script
            .lock()
            .unwrap()
            .sticky
            .insert(kind.name(), reply);
        self
    }

    /// Answer the next request of `kind` with `reply`, once. Queued replies
    /// are used in order before falling back to `on`.
    pub fn once(&self, kind: Kind, reply: Reply) -> &Self {
        self.shared
            .script
            .lock()
            .unwrap()
            .queued
            .entry(kind.name())
            .or_default()
            .push_back(reply);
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
    let kind = kind_name(&request);
    shared.requests.lock().unwrap().push(request);
    let reply = shared.script.lock().unwrap().next(&kind);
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
        ray.on(Kind::Status, Reply::status(FakeStatus::new(1)));
        ray.once(Kind::Status, Reply::ok("first"));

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
        ray.on(Kind::Status, Reply::close());
        assert!(ask(&ray, IpcMessage::Status).await.is_err());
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
