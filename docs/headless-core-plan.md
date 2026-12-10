# Nestwork — headless core v1 plan (Rust engine + `nest` CLI, no UI)

Planner: research sub-agent, 2026-12-07. Repo `~/nestwork` (`main`, docs only). Network base: Option A, Rayfish.
Rayfish source read: tag **v0.5.21** (commit `26b77034f92bdd7ca3bf34ceb8273a3f155a3c93`, 2026-12-06), shallow clone in `/tmp/rayfish-src`. It is the newest tag.
All paths below marked `rf:` are inside that clone.

A compile probe (`/tmp/nw-probe`, outside the repo) proved the dependency set builds on this Mac (Rust 1.97.1, macOS 26.5.1):
`ray-proto` (git, tag v0.5.21) + `russh 0.66.1` (`ring`) + `russh-sftp 4.0.0` + `listeners 0.6.1` + `arboard 3.7.0` + `tokio`. A msgpack `Status` → `Ok` round-trip over a `UnixStream::pair` with `ray_proto::ipc::{framed,send,recv}` worked. `listeners::get_all()` worked without root. Cold build: ~3 min (iroh is pulled in by `ray-proto`).

---

## 1. Findings — what Rayfish really offers

### 1.1 `ray-proto` (the frontend protocol)
| Fact | Where |
|---|---|
| Crate `ray-proto` **0.1.22** inside the Rayfish workspace. Modules: `ipc`, `invite`, `settings`, `firewall`, `policy`, `types`. | `rf:ray-proto/Cargo.toml`, `rf:ray-proto/src/lib.rs` |
| **crates.io has only `ray-proto 0.1.6` (2026-07-07)** — 16 versions stale. Workspace has `publish = false`. → **Use a git dependency pinned to the tag**: `ray-proto = { git = "https://github.com/rayfish/rayfish", tag = "v0.5.21" }`. Verified it builds. | `rf:Cargo.toml` `[workspace.metadata.release] publish = false`; crates.io API |
| One enum `IpcMessage` holds **all requests and all responses** (≈80 request variants). | `rf:ray-proto/src/ipc.rs:44-798` |
| Wire: 4-byte big-endian length prefix (`LengthDelimitedCodec`), body = msgpack **named maps** (`rmp_serde::to_vec_named`), max frame **1 MiB** (`MAX_FRAME_LEN`). Helpers: `framed()`, `send()`, `recv()`, `MsgpackCodec`. | `rf:ray-proto/src/ipc.rs:1730, 1841-1890, 2082-2108` |
| **One request, one response per connection.** No event/push stream. Only exception: `Logs` (stream of `LogChunk`). → Online state and peer lists must be **polled** with `Status` (and `Ping` for a live probe). The plan's idea of "events" is wrong. | `rf:AGENTS.md` ("IPC is one request, one response"); `rf:src/daemon/mesh/bootstrap.rs:1490-1540` (`handle_ipc_client` reads one request) |
| Transport: Unix socket `/var/run/rayfish.sock` (macOS), `/var/run/rayfish/rayfish.sock` (Linux), named pipe `\\.\pipe\rayfish` (Windows). The Windows client checks the pipe owner is `LocalSystem` (anti-squatting). The Unix client does no owner check. | `rf:ray-proto/src/ipc.rs:1898-2080` |
| `ipc::set_socket_path` is a process-global `OnceLock` (settable once). → Nestwork must **not** use `ipc::connect()`/`set_socket_path`; connect its own `UnixStream` to a configured path and wrap it with `ipc::framed()`. This also makes the fake daemon in tests easy. | `rf:ray-proto/src/ipc.rs:1895-1916` |
| The macOS signed app (NetworkExtension) **also** serves the same Unix socket, with a different auth rule (see 1.2). | `rf:src/daemon/mesh/bootstrap.rs:913-932` (`start_embedded_ipc`), `rf:ray-apple/src/lib.rs:424` |
| Daemon-side read timeout per request (`IPC_IO_TIMEOUT`); an undecodable request gets an `Error` reply, not a hang-up. | `rf:src/daemon/mesh/bootstrap.rs:1500-1530` |

Requests Nestwork v1 needs (all in `rf:ray-proto/src/ipc.rs`):
- Read (open to any local user): `Status` → `StatusResponse(NodeStatus)`; `Ping{peer,count,interval_ms}` → `PingResponse`; `FirewallShow` → `FirewallState`; `FirewallSshShow` → `FirewallSshState{enabled,port,networks}`; `Requests{network}` → `PendingRequests`; `Invitations`.
- Mutations (root or operator): `InviteCreate{network,expires_secs,hostname,reusable}` → `InviteCreated{code,id,expires_secs}`; `InviteList`, `InviteRevoke`; `Join{network_key,invite,coordinator,…}` → `Joined`; `AcceptRequest`/`DenyRequest`; `FirewallSshAllow{network,peer,users,allow}`; `FirewallAdd{direction,action,protocol,port,peer,network}` / `FirewallRemove{index}`; `Kick`.
- Invite codes: `bs58(network_pubkey ‖ coordinator ‖ secret(16) ‖ blake3-checksum(4))`, max 120 chars. Decode with `ray_proto::invite::decode_invite_code`, then send `Join{network_key, invite: Some(secret), coordinator: Some(..)}` — exactly what `ray join` does. | `rf:ray-proto/src/invite.rs`, `rf:src/cli/network.rs:88-112`

Peers, names, online state (`rf:ray-proto/src/ipc.rs:1419-1730`):
- `NodeStatus { endpoint_id, active, daemon_version, networks: Vec<NetworkStatus>, pending_networks, inactive_networks, lan_peers, … }`.
- `NetworkStatus { name, role (Coordinator|Member|Direct), my_ipv6, my_hostname, network_key, member_count, peers: Vec<PeerStatus>, pending_requests, incompatible, … }`.
- `PeerStatus { endpoint_id, ipv6, hostname: Option, user_identity, is_own_device, incompatible, connection: Option<ConnectionInfo{conn_type Direct|Relay|Tor|Unknown, rtt_ms,…}>, state: PeerState, is_coordinator, … }`.
- `PeerState`: `Active` (live link) / `Idle` (no link, **presumed reachable**, the default) / `Offline` (a reach attempt failed). So "Idle" is not "off". Nestwork shows `online` = Active, `unknown` = Idle, `offline` = Offline; `nest ping` gives the truth.
- One machine can appear in several networks → **dedupe by `endpoint_id`**.
- Names: Magic DNS answers `.ray` names via a magic IP routed through the TUN (`rf:src/dns/mod.rs:1-16`). Nestwork should **dial `PeerStatus.ipv6` directly**, not DNS names (works without DNS, testable).

### 1.2 Caller check on the daemon socket
- Socket mode is **0666**; authority is a per-request kernel peer-credential check (`stream.peer_cred()`). `rf:src/daemon/mesh/bootstrap.rs:1220-1225`, `:1496`.
- `Daemon::is_open_read` = reads open to **any local user** (`Status`, `Ping`, `FirewallShow`, `FirewallSshShow`, `Requests`, `Invitations`, …). Everything else needs **root or `operator_uid`**. `SetOperator` is root-only. Path-based `SendFile` is root-only. `rf:src/daemon/ipc_dispatch.rs:15-140`.
- macOS app mode (`IpcHost::PacketTunnel{owner_uid}`): mutations allowed for root or **the macOS user who connected the app**; no operator setting. `rf:src/daemon/mesh/bootstrap.rs:947-990`.
- Consequence for Nestwork: running as the user, it can read status at once, but **invites, join, SSH grants and firewall rules fail with "permission denied … sudo ray set-operator <user>"** until the user runs that once per machine (standalone daemon). The plan's §2.1 "admin password once" must include this step.
- Note for §6: any local user can read `Status` (it includes `network_key`, hostnames, IPs). Not a secret leak of invites, but worth knowing.

### 1.3 Mesh SSH and SFTP
- **Plain SSH over TCP, not a ray-specific channel.** The daemon runs an embedded russh server on the node's mesh IPv6; peers connect to `[<peer mesh ipv6>]:22` (the daemon NATs 22 → internal `30022`; the mesh port is configurable and reported in `FirewallSshState.port`). `rf:src/ssh.rs:1-60`, `rf:src/forward.rs:91-160`.
- **Auth method `none`**, username = requested local account. The peer identity comes from the source mesh IP (anti-spoof in the forwarder); the peer must be on a shared network's `ssh_allow` list (`ray firewall ssh allow <net> <peer>`), users: empty = any non-root, list, or `*` incl. root. `rf:src/ssh.rs:742-767` (`auth_none`), `rf:src/ssh/protocol.rs:10-26` (`MethodKind::None`, compression off).
- Mesh SSH is **off by default** (`ray firewall ssh on`); when on, the daemon installs a firewall passthrough rule for the SSH port. `rf:src/firewall.rs:168-190`.
- **Host key:** reuses the system sshd ed25519 key if found, else a generated key. → Nestwork's client **must still verify host keys** (pin per Rayfish endpoint id, trust-on-first-use). `rf:src/ssh/host_keys.rs:1-35`.
- Supported channels (Unix): shell/exec with PTY, `sftp` subsystem, `direct-tcpip` (`ssh -L`, goes anywhere the host can reach incl. loopback), **`direct-streamlocal`** (connects to a Unix socket **as the login user** in a forked child), reverse forwards, agent forwarding. No X11. Caps: 256 conns total, per-peer caps, 256 forwarded channels. `rf:src/ssh.rs:20-45, 770-900`.
- **SFTP runs the host's OpenSSH `sftp-server` binary** (from `sshd -T` or known paths). macOS has `/usr/libexec/sftp-server` (checked). `rf:src/ssh/host_keys.rs:131-170`.
- Windows: SSH supported (account token, PowerShell), `direct-tcpip` yes, **no `direct-streamlocal`**, self-connections refused, **SFTP only if `C:\Windows\System32\OpenSSH\sftp-server.exe` exists** (optional Windows "OpenSSH Server" feature). `rf:src/ssh_windows.rs:1-5, 573-610, 703-712`, `rf:src/ssh_windows/login.rs:706`.
- macOS app mode: mesh SSH runs in a launchd helper (`SMAppService`), user must approve it in Login Items. `rf:macos/README.md:86-92`, `rf:src/ssh/app_helper.rs:1-10`.
- Client side: `russh 0.66.1` client has `authenticate_none`, `channel_open_direct_tcpip`, `channel_open_direct_streamlocal`, `request_pty`, `request_subsystem`, `window_change`, `Channel::into_stream`. `russh-sftp 4.0.0` `SftpSession::new(stream)` works on any `AsyncRead+AsyncWrite` (no russh version coupling), has `read_dir`, `open`, `metadata`, `symlink_metadata`, `canonicalize`, `set_timeout`. Checked in `~/.cargo/registry/src/*/russh-0.66.1/src/client/mod.rs:347,913,938` and `russh-sftp-4.0.0/src/client/session.rs`.

### 1.4 Port sharing — the plan is wrong here
- `--expose MESH_PORT=LOOPBACK:PORT` and `--forward` exist **only on `ray rootless`**, a **Linux-only** user-mode mesh with SOCKS5/HTTP proxies. There is **no IPC message** for expose/forward; the normal daemon has no such feature. `rf:src/cli/args.rs:175-190` (`#[cfg(target_os = "linux")] Rootless`), `rf:src/rootless/mod.rs:1-2`, `rf:src/main.rs:305-322`.
- What the normal daemon does: inbound TCP is **denied by default**; a service becomes reachable by a firewall **allow rule** (`FirewallAdd`, operator). Services listening on `0.0.0.0` (IPv4 wildcard) are bridged onto the mesh IPv6 by **v4bridge** (Mac/Linux). **Services bound to `127.0.0.1` are deliberately never bridged.** `rf:src/firewall.rs:1-60`, `rf:src/v4bridge.rs:1-45`.
- So "share this port" in Nestwork = two cases:
  1. Wildcard listener (`0.0.0.0`/`::`): add a firewall allow rule (optionally per peer) → `http://[mesh-ip]:3000` works for every program.
  2. Loopback-only listener: **client-side SSH local forward** over mesh SSH (`direct-tcpip` to `127.0.0.1:<port>` on the remote; Rayfish explicitly allows loopback targets). `nest forward desktop:3000` opens `127.0.0.1:13000` on this machine. Works only through Nestwork (or `ssh -L`), not for "any program by mesh address".

### 1.5 Other crate checks (crates.io, 2026-12-07)
| Crate | Plan says | Current | Fit |
|---|---|---|---|
| russh | Eugeny/russh | **0.66.1**, repo moved to `warp-tech/russh`; MSRV 1.89. Rayfish uses 0.64.1 (server). | Good. Use `default-features=false, features=["ring"]` (same crypto as Rayfish, no aws-lc C build). Rayfish disables compression because russh zlib breaks → keep compression off. |
| russh-sftp | — | **4.0.0** (2026-11-21), transport-agnostic. | Good. Also has a server side (useful for tests, but real `sftp-server` is better). Paths are `String` → non-UTF-8 names are a limit. |
| arboard | 1Password | **3.7.0**. Text get/set. No change notification, no read of "concealed" marker; `SetExtApple::exclude_from_history` only on write. | Good for get/set. Change detection = poll + hash. Password-manager skip needs a small per-OS check (macOS `org.nspasteboard.ConcealedType` via `objc2-app-kit`, which arboard already pulls). |
| listeners | GyulyVGC | **0.6.1**. `get_all()` returns **all** TCP/UDP sockets (incl. Established) → must filter `TcpState::Listen`. Without root, other users' processes may lack names. | Good. |
| ray-proto | "Rayfish's protocol" | git tag only (see 1.1). Pulls iroh (heavy compile). | Good, isolate in one module. |
| PTY on the client | "PTY in the CLI" | The **remote** allocates the PTY (`request_pty`). The CLI needs only raw terminal mode + size + resize: `crossterm 0.29`. No `portable-pty` needed. | — |

### 1.6 Where `docs/plan.md` is wrong or incomplete
1. §2.2/§3.4/§2.3 "Ports = Rayfish's built-in port sharing (`--expose`)": `--expose` is Linux-rootless only; desktop daemon has no expose. Use firewall allow (+v4bridge) or SSH local forward (1.4).
2. §2.2 "`ray-proto` … status, machines list": true, but there are **no events**; poll `Status`. Not published current on crates.io → git dep.
3. §2.1 admin step: also needs `sudo ray set-operator <user>` (standalone daemon) for invites/join/SSH grants/firewall from the user-run app. Mesh SSH must be turned on (`ray firewall ssh on`) and grants added per network.
4. §2.2 "SFTP built in": it runs the OS's `sftp-server`. **Windows has no SFTP** unless the optional OpenSSH Server feature is installed.
5. §2.2 "No passwords or keys to set up": true for user auth; **host keys still need pinning** in our client.
6. §3.4 Gotcha 1: a `127.0.0.1` service is never bridged by design — the fix is an SSH forward, not a Rayfish setting.
7. §2.3 russh repo is now `warp-tech/russh`.
8. §6 "Rayfish checks which user is asking": correct (kernel peer creds), but reads are open to every local user.
9. §3.3 password-manager skip: arboard cannot read the concealed marker; needs per-OS code.

---

## 2. Approach and why

**Shape:** one Cargo workspace, three crates (plus the menu bar app crates `nest-ui` and `nest-app`, NW-18):
- `nest-core` (library, the "app engine"): one module per area. Pure async (`tokio`). A UI links it for Rayfish calls (see the macOS app paragraph below).
- `nest-cli` (binary **`nest`**): thin clap front-end over `nest-core`.
- `nest-testkit` (dev-only library): fake Rayfish daemon, local russh test server, temp homes, two-engine harness.

**Network control:** `nest-core::ray` speaks `ray-proto` over the daemon socket, **one connection per request**, client timeout (5 s default, 30 s for `Join`), path from config (default per OS, env override `NEST_RAY_SOCKET` for tests). Before sending a mutation, check that the socket is owned by root (uid 0) and is a socket, not a symlink (Unix) — a test-only setting allows the current uid. Translate the two known permission errors into one clear message with the `set-operator` fix.

**Files + terminal:** `nest-core::ssh` = russh client to `[peer.ipv6]:<ssh port>` with `authenticate_none(user)`, compression off, keepalive, connect timeout. Host keys pinned per Rayfish `endpoint_id` in `known_peers.toml` (TOFU; mismatch = hard error with both fingerprints). `files` = SFTP over that session. `term` = PTY shell/exec over that session; CLI does raw mode.

**Engine-to-engine link (clipboard, remote services list): "nest-link" over mesh SSH `direct-streamlocal`.**
- Each engine listens on a Unix socket `~/.nestwork/run/link.sock` (dir 0700, socket 0600). A peer engine opens mesh SSH to that machine as the remote user, then opens a `direct-streamlocal` channel to that path. Rayfish connects it **as the login user** (`as_user::connect`), so only someone already allowed to SSH in as that user can reach it.
- Inside the channel: a small framed protocol (length-prefixed msgpack, max 1 MiB) with a **mutual handshake using per-machine Ed25519 keys** (Nestwork's own identity, `~/.nestwork/identity.key`, 0600). Both sides send a fresh 32-byte nonce, then sign `"nestwork-link/1" ‖ both nonces ‖ both public keys ‖ claimed ray endpoint ids`. The server accepts only keys on its **approved list**; unknown keys are recorded as *pending* for `nest approve`. This is the §6 "app-level per-machine approval", a second lock on top of Rayfish's SSH grant. The SSH channel already encrypts; we only authenticate (no home-made encryption).
- RPCs v1: `Hello/Auth`, `ClipboardPush{text, origin, seq}`, `ClipboardGet`, `ListServices`, `Ping`. Unknown RPC → error frame, not disconnect.

**Why this transport:** no new listener on the mesh, no extra firewall rule, no operator rights, reuses Rayfish's peer authorization and encryption, and works the same in tests (the testkit SSH server implements `direct-streamlocal` to a temp socket). Remote socket path: `<remote home>/.nestwork/run/link.sock`; remote home learned once via SFTP `canonicalize(".")` and cached.

**Device OS (orchestrator decision M-R5):** the one exception to "no new listener on the mesh". Mesh SSH is often off on Windows peers, so the OS word (shown in the app window) does not ride nest-link: every engine listens on its own mesh addresses only (`200::/7`, none on standby), TCP 47318, accepts mesh addresses only, reads at most 32 bytes, answers only the exact line `nestwork-os/1\n` with one of `macos`/`windows`/`linux`/`other` and closes, 2 s for the whole exchange (4 connections at once). It carries no key, name or user data, is display-only (not signed), and is reached only where Rayfish's firewall (and Windows Firewall's `Nestwork-Mesh-In` rule) lets the asker in. Engines ask a peer when it connects, and every 5 minutes while it stays connected without an answer; at most once a minute each, 2 at a time. Code: `nest-core/src/services/device_os.rs`.

**Device OS firewall rule (orchestrator decision M-R6):** the one exception to "no extra firewall rule, no operator rights". Rayfish denies inbound TCP by default (rf:src/firewall.rs:16-27), so the engine (`nestwork daemon`, the app's engine) keeps one narrow rule per network it is on: `FirewallAdd { in, allow, tcp, port 47318, peer: any, network: <name> }` (shown `in allow tcp 47318 any <name>`, local). One per network, not one on every network, so a user's deny rule for one network keeps only that network without it. Checked at engine start and every 60 s while Rayfish is up (no read or change on standby or without a reading); added only where neither this rule nor the same allow rule suggested by the network is there; never on network `any` (not tellable from every network) and never where an inbound deny rule may stop TCP 47318 on that network, on `any`, or on another network a current member shares (`networks_in_reach`; the new rule would go first and override it; logged once per run). A rule that goes missing after it was seen or added is added back once per run; the next time it is left out until the engine restarts (logged once). Rayfish refusing (not operator, socket not root's): no change for 30 min, logged once per run; another error: that network waits 5 min. Its log lines go to the engine's stderr (its log file; Nestwork installs no `tracing` subscriber) and carry counts, never a network name. `share`/`unshare` refuse port 47318 (usage, exit 2, nothing sent); `rules_still_allowing` lists the rule (it lets in TCP 47318, also after the engine stopped, after uninstall and after leaving); `close` never removes it and names it apart, like mesh SSH, as letting in TCP 47318 (Nestwork's system answer), never a reason to exit 1; `status` has one line naming the networks with an allow rule for the port, those a deny rule closes (the engine's own check), and those with no rule (never "yet": the engine may not run, lack operator rights or have given up). Operator rights come only from the installs that set up Rayfish as administrator (`install.sh --with-rayfish`, `install.ps1 -WithRayfish`, the Mac app's Rayfish setup) or `ray set-operator`. The engine's log line names each refusal's own reason (Rayfish's permission refusal with Nestwork's hint for that daemon mode, or the socket owner check, nothing sent); any other error is logged by its kind only. Rayfish keeps the rule after `ray leave` (rf:src/daemon/network_registry.rs:958-970, 1048-1062); it matches nobody until this machine is on that network again. Windows Firewall is never changed by it (`Nestwork-Mesh-In` covers it). Code: `nest-core/src/services/device_os/rule.rs`, `RayAdmin::allow_device_os_port`.

**Local control boundary:** `nest daemon` (foreground engine for v1; launchd/systemd install is out of scope) owns clipboard watch + link server. The CLI talks to it over `~/.nestwork/run/control.sock`:
- dir `~/.nestwork/run` created 0700, refused if it is a symlink or owned by another uid; socket 0600;
- **every connection: `peer_cred().uid() == getuid()`**, else close without reading;
- single-instance lock file; stale socket removed only when connect gets `ConnectionRefused` (same pattern as Rayfish `bind_ipc_socket`, `rf:src/daemon/mesh/bootstrap.rs:1115-1150`);
- frame cap, read timeout, max concurrent connections.
- Limit (stated honestly): other programs **of the same user** can still connect; the OS gives no cheaper way to tell them apart. Open question Q6.
Commands that need no long-lived state (`status`, `ls`, `cat`, `shell`, `forward`, `invite`) run in-process in the CLI; the control socket carries engine state (clipboard on/off/push, approvals, pending list, engine status) and every request that dials a peer engine over nest-link (`clip push`/`pull <peer>`, `services <peer>`), so `identity.key` stays in the engine process. The control protocol is the serialized `Engine` API, so a UI can call the same functions in-process.

**macOS menu bar app (NW-18, `crates/nest-app` + `crates/nest-ui`; plan-menubar §2.2, §10):** the UI does not host the engine in its own process. The engine runs as a per-user LaunchAgent (`<app exe> --engine`, label `app.nestwork.Nestwork.engine`); the app talks to it over the same control socket as the CLI, so `nestwork daemon` and the app never fight for the engine lock and `identity.key` stays in the engine process. The app still links `nest-core` and makes Rayfish reads and mutations in-process through `ray::RayClient`/`RayAdmin`, exactly as the CLI does. Quitting the menu leaves the engine running. This replaces the earlier "a UI calls the Engine methods in-process".

**Clipboard:** trait `Clipboard { get_text, set_text, is_concealed }`; backends `ArboardClipboard` and `MemoryClipboard`. Watcher polls every 500 ms, hashes text, ignores its own last write (echo loop guard), skips concealed copies (macOS marker; Linux `x-kde-passwordManagerHint` later), caps size at 256 KiB. **v1 default: on demand** (`nest clip push <peer>`, `nest clip pull <peer>`); `nest clip auto on` turns on automatic push to approved, reachable peers. (§3.3 is still open; this default is the safe one.)

**Services:** `listeners::get_all()` filtered to `Listen`, grouped by port, classified: `wildcard` (reachable via mesh if firewall allows), `loopback` (needs forward), `specific-ip`. Remote list via nest-link `ListServices`. Share = firewall allow rule via ray mutations; forward = SSH `direct-tcpip`, local listener bound to **127.0.0.1 only**.

## 3. Alternatives rejected
| Alternative | Why not |
|---|---|
| Hand-mirror a subset of `IpcMessage` to avoid the iroh compile | Rayfish's own docs say frontends must not mirror it; enum tags and field names drift every few days. Pay the compile once. |
| `ray-proto` from crates.io | 0.1.6 is 16 versions behind the daemon; IPC types changed. |
| Engine link as our own TCP listener on the mesh IPv6 | Needs an operator firewall rule per port, a second auth path (source-IP → identity via `Status`), and macOS app-mode listener rules to test. SSH streamlocal reuses what exists. |
| Clipboard via Rayfish file sending (`SendFileFd`) | Goes through offers/accept, lands in the download dir, root-only settings, wrong UX. |
| `ssh exec nest link-stdio` on the remote | Needs `nest` on the remote PATH; streamlocal does not. Keep as fallback for Windows later. |
| One crate per area (8–9 crates) | More `Cargo.toml` churn for workers; one core crate with pre-declared modules lets slices run in parallel without touching `lib.rs`. |
| `portable-pty` in the CLI | The remote allocates the PTY; client needs raw mode only. |
| Relying on DNS names (`desktop.ray`) | Needs Magic DNS working; `PeerStatus.ipv6` is exact and testable. |

## 4. Workspace layout
```
nestwork/
  Cargo.toml                 # [workspace] resolver="3", members=crates/*; [workspace.package] edition="2024", rust-version="1.91", license
                             # [workspace.dependencies] pinned versions (see below); [workspace.lints] rust.unsafe_code="forbid", clippy::all="warn"
  rust-toolchain.toml        # channel = "1.97.1", components = ["rustfmt","clippy"]
  .cargo/config.toml         # aliases: `cargo t` = test --workspace, `cargo lint` = clippy --workspace --all-targets -- -D warnings
  scripts/check.sh           # fmt --check && clippy -D warnings && test --workspace (no CI; `just` is not installed)
  AGENTS.md  REVIEW.md
  docs/manual-tests.md       # hand checks (slice S10)
  crates/
    nest-core/src/
      lib.rs                 # declares all modules (S0) — later slices do not edit it
      error.rs  config.rs    # paths: ~/.nestwork/{config.toml,identity.key,approvals.toml,known_peers.toml,run/}
      ray/      mod.rs client.rs model.rs (Peer, dedupe, online state) mutate.rs
      ssh/      mod.rs connect.rs hostkeys.rs
      files.rs  term.rs  forward.rs
      identity.rs approvals.rs
      link/     mod.rs codec.rs handshake.rs rpc.rs server.rs client.rs
      clip/     mod.rs arboard_backend.rs memory.rs concealed.rs watcher.rs sync.rs
      services.rs
      control/  mod.rs server.rs client.rs   # local boundary
      engine.rs                               # Engine API used by control + CLI (+ UI later)
    nest-cli/src/  main.rs cmd/{status,invite,join,peers,ls,cat,shell,exec,clip,services,share,forward,approve,daemon}.rs
    nest-testkit/src/ fake_ray.rs ssh_server.rs homes.rs two_engines.rs
```
Pinned workspace deps: `ray-proto` (git, tag v0.5.21), `russh 0.66.1` (ring), `russh-sftp 4.0.0`, `arboard 3.7.0`, `listeners 0.6.1`, `tokio 1.54`, `tokio-util 0.7` (codec), `rmp-serde 1`, `serde 1`, `clap 4`, `crossterm 0.29`, `ed25519-dalek` (version compatible with russh's, e.g. `3`), `rand`, `toml`, `thiserror 2`, `anyhow` (CLI only), `tracing`, `tempfile` (dev). `unsafe_code = "forbid"` everywhere except `clip/concealed.rs` (macOS objc2 call; `#[allow]` scoped to that file, High review).

## 5. Slices
Tier: **High** = auth / permissions / control boundary / terminal access / credentials. Each slice: tests run with `scripts/check.sh` on this Mac, no Rayfish, no second machine, no sudo, no network access beyond crates download.

### S0 — Workspace scaffold + AGENTS.md (Low)
Do: layout of §4 with module stubs (`todo!()`-free: empty modules or `pub struct` placeholders), `nest --help` and `nest --version`, `scripts/check.sh`, `.gitignore` (`/target`), `rust-toolchain.toml`, `AGENTS.md` (content below), workspace lints, `error.rs` (`thiserror` enum `NestError` with kinds: `RayUnavailable`, `RayPermission{hint}`, `PeerOffline`, `Timeout`, `HostKeyMismatch`, `NotApproved`, `Protocol`, `Io`), `config.rs` (home override via `NEST_HOME` for tests).
Done when: `scripts/check.sh` passes on a clean clone; `cargo build` has all pinned deps resolving (incl. `ray-proto` git tag); `nest --help` lists the planned subcommands as "not yet implemented" errors with exit code 2.
Must work: `NEST_HOME` unset → `~/.nestwork`; set to a temp dir → all paths under it; path with spaces; no network calls at startup.
AGENTS.md content:
```
# Nestwork
Private mesh network app. This repo: headless engine (Rust) + `nest` CLI. No UI yet.
Network base: Rayfish (pinned git tag in Cargo.toml). Never modify Rayfish; talk to it via ray-proto only.
## Build & test
scripts/check.sh   # cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace
Tests must not need: a Rayfish daemon, a second machine, sudo, network, or the real clipboard. Use nest-testkit.
Tests needing a real clipboard/terminal are #[ignore] with a reason string.
## Rules
- Async = tokio. No blocking calls on runtime threads (use spawn_blocking for arboard/listeners).
- unsafe_code is forbidden except crates/nest-core/src/clip/concealed.rs.
- One ray-proto connection per request; always with a timeout. Never call ray_proto::ipc::connect/set_socket_path.
- Dial peers by PeerStatus.ipv6, never DNS names.
- Never log invite codes, keys, clipboard text, or file contents. Log sizes and ids only.
- Files with secrets (identity.key, approvals.toml, known_peers.toml) are created 0600 in a 0700 dir; refuse symlinks.
- Every socket/frame reader has a max frame size and a read timeout.
- New wire structs: msgpack named maps (rmp_serde::to_vec_named); add fields with #[serde(default)].
- lib.rs module list is fixed by S0; add files inside your module only.
- Conventional commits. No pushing; no remote exists.
## Security-critical paths (High review)
ray/mutate.rs, ssh/, term.rs, forward.rs, identity.rs, approvals.rs, link/, control/, clip/concealed.rs, clip/sync.rs
```

### S1 — Rayfish client, read side (Medium) — needs S0
Do: `ray::client` (connect path, per-request timeout, `MAX_FRAME_LEN`, map `Error{message}` → `NestError`), `ray::model` (`Machine { endpoint_id, hostname, ipv6, networks, state: Online|Unknown|Offline, conn: Direct|Relay|…, rtt_ms, is_coordinator, is_self }`, dedupe across networks), `ping`. Testkit `fake_ray`: `UnixListener` in a temp dir, scripted replies per request, knobs: delay, close without reply, garbage bytes, oversize frame, `Error{"permission denied…"}`. CLI: `nest status`, `nest peers [--json]`, `nest ping <peer>`.
Done when: CLI output and JSON against fake daemon match golden tests; all edge cases below have tests.
Must work: socket missing → "Rayfish is not running" (exit 3); socket exists but connect refused; daemon slow → timeout error within 5 s ± 0.5; reply is wrong variant → Protocol error; oversize/garbage frame → error, no panic; zero networks → "no networks yet" (not an error); same peer in 2 networks → one row, both networks listed; peer without hostname → short id; `Idle` shown as unknown, not offline; `incompatible` peer flagged; 20 concurrent `status` calls succeed (one connection each); peer name lookup ambiguous (two hosts same name in different networks) → error listing both.

### S2 — Rayfish client, mutations (High) — needs S1
Do: `ray::mutate`: `invite create/list/revoke`, `join <code>` (decode with `ray_proto::invite::decode_invite_code`, `Join{…}`), `requests/accept/deny`, `ssh status/allow/deny`, `firewall allow-port/remove`. Socket ownership check before any mutation. Permission errors → one message with the right fix per OS (`sudo ray set-operator $USER`; macOS app mode: "connect the Rayfish app as this user"). CLI: `nest invite …`, `nest join`, `nest requests …`, `nest ssh-access …`.
Done when: each command tested against fake daemon incl. the exact request sent (assert decoded request fields).
Must work: invalid/truncated/too long (>120 chars) invite code → local error, nothing sent; code never printed in logs or errors (test captures tracing output); expired/used invite → daemon error passed through; join timeout 30 s; socket owned by non-root → refuse mutation (reads still OK); socket path is a symlink → refuse; operator not set → permission hint; `reusable` + `hostname` together → local error (daemon rejects too); network name unknown → clear error; repeated `invite revoke` of the same id → second call reports "already revoked/unknown", not a crash.

### S3 — Mesh SSH client + test SSH server (High) — needs S0 (parallel with S1, S5)
Do: `ssh::connect(peer, user)` → session handle; `authenticate_none`; compression off; connect timeout 10 s; keepalive 15 s; `ssh::hostkeys` TOFU store keyed by endpoint id (first use → store + report "new host key <fp>"; mismatch → `HostKeyMismatch`, no session; `nest trust-reset <peer>` to clear). Default login user = local username, per-peer override in config. Testkit `ssh_server`: russh server on `[::1]:0`, `none` auth with allowed-user list, fixed or random host key, handlers: exec (spawn `/bin/sh -c`), shell with PTY (spawn via `tokio::process` + a pty crate in testkit only, or an echo-PTY stub), `sftp` subsystem piping to `/usr/libexec/sftp-server` (Linux: `/usr/lib/openssh/sftp-server`, skip test if absent), `direct-tcpip`, `direct-streamlocal`.
Done when: connect/auth/exec round-trip test passes; host-key pin tests pass.
Must work: server down → `PeerOffline` fast (refused) and on black-hole address → `Timeout` at 10 s (use a non-routable test address or a listener that never accepts); user rejected → `NotAuthorized` with hint "ray firewall ssh allow"; host key changes → refuse; known_peers file corrupt → error naming the file, no overwrite; concurrent connects to same peer share nothing unsafe (two sessions ok); peer with no ipv6 in status → error.

### S4 — Files over SFTP (Medium) — needs S3
Do: `files::list(peer, path)` → entries `{name, kind: Dir|File|Symlink|Other, size, mtime, mode}`, dirs first then name; `files::read(peer, path, max_bytes)` → bytes + `truncated` + `is_binary` (NUL in first 8 KiB); `~`/relative paths → remote home via `canonicalize(".")`. CLI: `nest ls <peer>:<path>`, `nest cat <peer>:<path> [--max N]`.
Done when: tests against testkit server + real `sftp-server` over a temp tree.
Must work: empty dir; missing path → NotFound; permission denied (chmod 000 dir in temp) → PermissionDenied; file exactly `max` bytes vs `max+1`; 0-byte file; binary file → `cat` refuses unless `--binary`; directory with 10 000 entries → listed with cap (default 5 000, `truncated: true`); symlink loop → listed as symlink, not followed; names with spaces/newlines/unicode; non-UTF-8 name → shown lossy with a marker (russh-sftp limit, document); path with `..` allowed (SSH user rights are the boundary — no fake jail, see Q3); session dropped mid-read → error, no partial output marked as complete.

### S5 — Identity, approvals, nest-link protocol (High) — needs S0 (parallel with S1, S3)
Do: `identity` (Ed25519 key create/load, 0600, fingerprint `nest:XXXX-XXXX-…` from public key), `approvals` (`approved`, `pending` with first-seen time and claimed name/endpoint id; approve/deny/revoke; atomic write via temp + rename), `link::codec` (u32 BE length, max 1 MiB, msgpack named), `link::handshake` (mutual, nonces, signature over transcript, 5 s timeout), `link::rpc` types, `link::server` generic over `AsyncRead+AsyncWrite` streams, `link::client`.
Done when: handshake + RPC tests over `tokio::io::duplex`; approvals file tests.
Must work: unknown client key → rejected, added to pending once (repeat attempts update `last_seen`, no duplicates, pending list capped at 50); revoked key → rejected; replayed handshake transcript → rejected (fresh nonce); wrong signature, truncated frame, frame > 1 MiB, wrong protocol version string, slow-loris (no bytes for 5 s) → close; server key changed for a known peer → client refuses (pin like SSH); identity file with mode 0644 → refuse to load with fix hint; identity dir is a symlink → refuse; 100 concurrent handshakes → all complete or are refused, no deadlock; unknown RPC → error frame, connection stays usable.

### S6 — Engine + local control boundary (High) — needs S5, S1
Do: `engine` (state: config, identity, approvals, ray client, peer cache refreshed by polling `Status` every 5 s while used), `control::server` (rules of §2: 0700 dir, 0600 socket, uid check per connection, single-instance lock, stale socket handling, frame cap, timeouts, max 32 connections), link server bound at `run/link.sock` (0600), `control::client`. CLI: `nest daemon` (foreground, Ctrl-C clean shutdown removes sockets), `nest engine status`, `nest pending`, `nest approve <fp|name>`, `nest deny`, `nest revoke`, `nest machines` (approved list).
Done when: tests with two temp homes; control requests round-trip; boundary tests pass.
Must work: second `nest daemon` → "already running" exit; stale socket from a killed engine → removed and rebound; `run/` owned by another uid or a symlink → refuse to start; connection whose uid ≠ ours → closed without reply (test via an injected credential check function, since tests cannot change uid); client sends garbage/oversize → that connection closed, engine alive; engine not running → CLI says so (exit 3); approve unknown fingerprint → error; approve while engine down → works offline via file lock (or error clearly — choose one, document); concurrent approve + incoming handshake → no lost update (file lock).

### S7 — Terminal (High) — needs S3
Do: `term::open_shell(peer, user, size, term_env)` and `term::exec(peer, user, argv)`; CLI `nest shell <peer>` (crossterm raw mode with restore guard on drop/panic/signal, `TERM` passed, initial size, SIGWINCH → `window_change`, stdin → channel, channel → stdout/stderr, exit code passthrough, `~.` escape to disconnect), `nest exec <peer> -- cmd args` (no PTY, stdout/stderr separated, exit status).
Done when: exec tests against testkit server (exit codes, stderr, large output 10 MiB); shell test with the testkit PTY handler: send `echo hi\n`, read `hi`; resize request observed by server.
Must work: stdin not a TTY → shell falls back to no-PTY mode with a warning; peer drops mid-session → terminal restored, exit code 255 + message; exit-signal from remote → reported; 0x00 and invalid UTF-8 bytes pass through unchanged; very fast output does not block input (separate tasks); `exec` with no command → usage error; user not allowed → SSH auth error from S3.

### S8 — Clipboard (Medium; `concealed.rs` and `sync.rs` High) — needs S6, S3
Do: `clip` trait + `MemoryClipboard` + `ArboardClipboard` (calls in `spawn_blocking`), `concealed` (macOS: `NSPasteboard.generalPasteboard.types` contains `org.nspasteboard.ConcealedType` or `org.nspasteboard.TransientType`; other OS → false for now), `watcher` (poll 500 ms, hash, debounce), `sync` (push to a peer: SSH → streamlocal to remote `link.sock` → handshake → `ClipboardPush`; receiver: approved only, size cap 256 KiB, text only, set clipboard with `exclude_from_history`, record hash to stop echo). CLI: `nest clip push <peer>`, `nest clip pull <peer>`, `nest clip auto on|off`, `nest clip status`.
Done when: two-engine test (testkit two_engines + ssh_server streamlocal) moves text A → B memory clipboard and B → A pull; no echo loop.
Must work: empty clipboard → nothing sent; non-text clipboard → nothing sent, no error spam; text exactly 256 KiB vs +1 byte; concealed copy → not sent even in auto mode; peer offline → push fails within timeout, others still get it (auto); not approved on remote → `NotApproved` with "run `nest approve` on <peer>"; same text twice → sent once; A→B→A echo does not bounce; 3 rapid copies → last one wins on B; auto off → watcher sends nothing.

### S9 — Services + share + forward (Medium; firewall/forward parts High) — needs S2, S3, S6
Do: `services::scan()` (listeners, `spawn_blocking`, filter Listen, dedupe v4/v6 per port, classify, process name if known), RPC `ListServices` on link, `forward::local(peer, remote_port, local_port)` (bind `127.0.0.1` only; each accepted conn → SSH `direct-tcpip` to `127.0.0.1:remote_port` on peer). CLI: `nest services [peer]`, `nest share <port> [--peer <p>] [--network <n>]` (firewall allow; refuses ports with only loopback listeners and suggests `forward`), `nest unshare <port>`, `nest forward <peer>:<port> [--local N]`.
Done when: scan test with ephemeral listeners on `127.0.0.1`, `0.0.0.0`, `[::]`; share/unshare assert the exact `FirewallAdd`/`FirewallRemove` sent to fake daemon; forward test: echo server on testkit side reached through `nest forward`.
Must work: no listeners → empty list; port 0/65536/non-number → usage error; local forward port already in use → error; `--local` binding to non-loopback is not possible (no flag); remote port closed → that connection fails, forward keeps running; peer goes offline → forward stops with message; share same port twice → no duplicate rule (check `FirewallShow` first); unshare a port with no rule → clear message; services RPC from non-approved peer → refused.

### S10 — End-to-end harness + manual test checklist (Medium) — needs S4, S7, S8, S9
Do: one integration test that runs two engines + fake ray daemon (status lists the other engine's test SSH server address) + testkit SSH server, and exercises status → ls → cat → exec → clip push → services → forward. Write `docs/manual-tests.md` (list in §7).
Done when: test passes in < 60 s; checklist reviewed.

## 6. Order and parallel work (max 3 workers)
```
S0 ──┬── S1 ── S2 ───────────────┐
     ├── S3 ──┬── S4             ├── S9 ── S10
     │        └── S7             │
     └── S5 ── S6 (needs S1) ── S8 (needs S3)
```
- Wave 1 (after S0): **S1, S3, S5** in parallel.
- Wave 2: **S2** (after S1), **S4** and **S7** (after S3), **S6** (after S5+S1) — run 3 at a time, e.g. S2 + S4 + S6, then S7.
- Wave 3: **S8** (after S6+S3), **S9** (after S2+S3+S6).
- Wave 4: **S10**.
Conflict points: `nest-testkit` (S1 fake_ray, S3 ssh_server, S5/S6 two_engines) — separate files declared in S0. `nest-cli/src/main.rs` subcommand enum — S0 declares every subcommand so later slices fill in `cmd/*.rs` only.

| Slice | Tier | Why |
|---|---|---|
| S0 | Low | scaffold |
| S1 | Medium | read-only daemon client, hostile-input parsing |
| S2 | High | credentials (invites), permission changes (SSH grants, firewall) |
| S3 | High | host-key trust, SSH auth |
| S4 | Medium | read-only remote files |
| S5 | High | app-level auth, keys, approvals |
| S6 | High | local control boundary |
| S7 | High | terminal access |
| S8 | Medium (+High files) | clipboard can carry secrets; concealed skip; unsafe code |
| S9 | Medium (+High files) | opens ports (firewall), forwards |
| S10 | Medium | tests/docs |

## 7. What cannot be tested here — the user checks by hand
(`docs/manual-tests.md`, after §9 step 0 shows Rayfish works on 2+ machines)
1. Real daemon compatibility: `nest status/peers/ping` against Rayfish v0.5.21 on Mac (signed app mode **and** CLI daemon) and Linux. Fake daemon only proves our side of the format.
2. Permissions: without `set-operator` → clear hint; after `sudo ray set-operator $USER` → invites/join/ssh grants work. macOS app mode: works without operator for the connected user.
3. Mesh SSH: `ray firewall ssh on`, grant, then `nest shell desktop`, resize window, Ctrl-C, `vim`, exit codes; host key shown on first use; `nest ls`/`cat` (real `sftp-server`).
4. Link over real mesh SSH streamlocal: clipboard push Mac ↔ Linux; approval prompt flow; revoke stops it.
5. Real clipboard: arboard on macOS, Linux X11 and Wayland; 1Password/Bitwarden/KeePassXC copies are skipped on macOS.
6. Services: share a `0.0.0.0:3000` dev server → open `http://[mesh-ip]:3000` from the other machine (v4bridge); `127.0.0.1:5432` database via `nest forward`.
7. Offline/timeouts: shut a peer down, sleep a laptop, phone hotspot (relay) — check timeouts and messages; relayed SSH latency.
8. Windows: out of v1 headless scope (no streamlocal, SFTP needs OpenSSH Server feature, named-pipe control boundary). Check later.
9. Same-user program can reach the control socket (known limit, Q6).

## 8. Risks
| Risk | Effect | Mitigation |
|---|---|---|
| Rayfish IPC changes every few days | build or runtime decode errors after an upgrade | pin tag; one adapter module; upgrade = one PR bumping tag + golden tests; show `daemon_version` mismatch warning |
| No events → polling | 5 s staleness, extra daemon load | poll only while engine is used (exception, M-R5: with `device_os` on, as in `nestwork daemon` and the app's engine, one `Status` read every 15 s even when idle, for the OS answer's mesh addresses); `ping` on demand |
| Operator step forgotten | invites/grants fail | exact error hint; checklist |
| Mesh SSH off by default / per-network grants | terminal, files, clipboard all fail | `nest doctor`-style message from `FirewallSshShow` (S2) |
| Host key = system sshd key, or regenerated after reinstall | TOFU mismatch scares user | clear message + `nest trust-reset` |
| Remote login user name differs per machine | auth fails | per-peer `user` config (Q4) |
| Windows lacks streamlocal + SFTP | clipboard/files missing on Windows | later slice: `direct-tcpip` to loopback link port + same handshake; detect missing SFTP |
| iroh compile time (~3 min cold) | slow worker loops | shared `target/` per worktree is not possible; accept; keep `ray-proto` only in `nest-core` |
| `listeners` hides other users' processes without root | service list incomplete | show port without process name |
| Clipboard concealed detection is best-effort | a secret might travel in auto mode | auto off by default; on-demand push |
| `nest` name clashes with NestJS CLI (`@nestjs/cli` installs `nest`) on machines with Node | wrong binary runs | Q7 |
| Pre-1.0, unaudited Rayfish; SSH auth = network membership | a compromised member gets a shell | SSH grants per peer + Nestwork approvals; human review of High slices (L17) |

## 9. Open questions for the user
1. **Operator:** OK that each machine (standalone daemon) needs `sudo ray set-operator <you>` once so Nestwork can make invites, grant SSH and open ports? *Recommend yes.*
2. **Clipboard default:** on demand (push/pull command) with opt-in automatic? *Recommend yes for v1.*
3. **File tree scope:** whole account (SSH rights are the real boundary; terminal gives full access anyway) or chosen folders only (cosmetic)? *Recommend whole account.*
4. **Login user on other machines:** same user name everywhere, or set per machine? *Recommend default = same name, per-machine override.*
5. **Windows:** leave out of headless v1 (Mac + Linux first)? *Recommend yes.*
6. **Control boundary:** accept that other programs running as the same user can talk to the engine in v1 (only other users are blocked)? macOS code-signature check of the caller is possible later. *Recommend accept for v1.*
7. **Binary name:** `nest` clashes with NestJS's CLI. Keep `nest` or use `nestwork`/`nw`? *Recommend `nestwork` with optional `nest` alias.*
8. **Rayfish pin policy:** stay on v0.5.21 until v1 works, then bump deliberately? *Recommend yes.*

## 10. Proposed `REVIEW.md` settings
```
high_paths:
  - crates/nest-core/src/ray/mutate.rs     # sends invites/grants/firewall changes with operator rights
  - crates/nest-core/src/ssh/**            # host-key trust and SSH auth
  - crates/nest-core/src/term.rs           # remote shell = full control of a machine
  - crates/nest-core/src/forward.rs        # opens local listeners into remote services
  - crates/nest-core/src/identity.rs       # private key storage
  - crates/nest-core/src/approvals.rs      # who may use clipboard/services
  - crates/nest-core/src/link/**           # engine-to-engine auth and parsing hostile input
  - crates/nest-core/src/control/**        # local control boundary
  - crates/nest-core/src/clip/concealed.rs # only unsafe code; password-manager skip
  - crates/nest-core/src/clip/sync.rs      # moves possibly-secret text between machines
  - crates/nest-cli/src/cmd/shell.rs       # raw terminal mode and escape handling
  - Cargo.toml                             # dependency pins (supply chain: ray-proto git tag)
security_pass: on      # High slices touch auth, keys, terminal and a local socket boundary
nit_cap: 5             # keep reviews on substance; style is enforced by fmt + clippy -D warnings
```

---

## 11. Orchestrator decisions (2026-12-07) — binding for all slices
Accepted the plan after checking §1 claims in `/tmp/rayfish-src` (v0.5.21). The open questions are settled as the planner recommended; the user may override.
1. Operator step: yes — `sudo ray set-operator <user>` once per machine (standalone daemon). Document it in manual tests and in the permission hint.
2. Clipboard: on demand by default; `auto on` is opt-in.
3. File tree: whole account (SSH rights are the boundary).
4. Login user: same name as local by default, per-peer override in config.
5. ~~Windows: out of headless v1. Mac + Linux only. Code must compile on Linux too (cfg-gate macOS-only parts).~~
   **Superseded by NW-31 (user, 2026-12-07): Windows is in scope (cross-platform v1: releases, install scripts, Windows and Linux apps).**
6. Control boundary: other users blocked; same-user programs accepted in v1 (documented limit).
7. **Binary name: `nestwork`** (not `nest`, clashes with NestJS CLI). Everywhere the plan writes `nest <cmd>`, read `nestwork <cmd>`. Crate names stay `nest-core`, `nest-cli`, `nest-testkit`. Env vars stay `NEST_HOME`, `NEST_RAY_SOCKET`.
8. Rayfish pin: v0.5.21 until v1 works; bump on purpose later.
9. REVIEW.md: planner's §10 proposal, adopted. Nit cap 5.
10. **Coordinators: option A (user, 2026-12-07).** Two trusted machines hold the network key (coordinators); all others are plain members and can be kicked. Rayfish cannot revoke a key-holder (`src/daemon/mesh/runtime.rs:565`, no `ray admin` revoke). Lost/stolen coordinator → recovery = reset and re-create a fresh network (user accepts this cost). S2 impact: `nestwork` must not offer "make every machine coordinator"; when granting coordinator (if exposed at all) warn that it cannot be undone; kick of a coordinator → clear message pointing to re-create. Candidate later task: a guided "re-create network" flow.
11. **Android (user, 2026-12-10): a phone app in `android/`.** It embeds the Rayfish core through `ray-mobile` at the ray-proto tag, the only exception to "ray-proto only" (one VPN slot on Android; Rayfish's VpnService is not exported). Its own Cargo workspace; Kotlin + Compose UI. Details and the binding Android decisions: docs/android-plan.md §3.
