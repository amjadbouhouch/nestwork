# Android app plan (NW-A)

Goal: a small, fast Android app for Nestwork with Tailscale-like UX: one Connect switch, a
persistent notification with Connect/Disconnect, a quick settings tile, a device list (pinned
first, online dot, mesh address), device details (copy addresses, ping, direct or relayed),
and Add a device by invite code or QR code.

Decisions in §3 are binding for every Android slice (like headless-core-plan.md §11).

## 1. Findings (Rayfish v0.5.21, the pinned tag)

- Rayfish ships its own Android app: `android/` (Kotlin + Jetpack Compose, minSdk 26,
  targetSdk 35) over `ray-mobile/`, a UniFFI 0.29 wrapper of the Rayfish core
  (`rayfish` with `default-features = false`: no desktop daemon, SSH server or TUN device).
  License MPL-2.0: we read it for how the API is used; we copy no Kotlin from it.
- `ray-mobile` exposes one process-wide `Node` object: `new(config_dir)`, `start()`,
  `join(code)`, `create(name)`, `invite(network)`, `status()`, `up(tun_fd)`, `down()`,
  `stop()`, `set_dns_upstreams()`, `network_changed()`, `wake_peer()`, join requests,
  file offers, firewall (`ray-mobile/src/lib.rs`). The core runs **inside the app process**;
  there is no IPC socket and no daemon.
- Android allows **one VPN at a time** (`VpnService.Builder.establish()` takes the single
  slot). Rayfish's app keeps its VpnService unexported (`AndroidManifest.xml`,
  `android:exported="false"`), so no other app can drive it.
- The mesh is IPv6 only: the tunnel gets the node's `/128` in `200::/7`, magic DNS at
  `200::53`, search domain `ray`, MTU 1500 (`RayfishVpnService.kt:419-427`).
- `ray-mobile` needs one JNI call at startup (`Java_xyz_rayfish_android_RustlsInit_nativeInit`,
  `ray-mobile/src/lib.rs:42`) so iroh's TLS uses Android's trust store and its DNS reads the
  system servers. The Kotlin class `xyz.rayfish.android.RustlsInit` must therefore exist in our
  app with that name, and load our `.so` once with `System.loadLibrary`.
- `rustls-platform-verifier` ships its Kotlin AAR inside its crate (`maven/` folder,
  version `=0.7.0` pinned by `ray-mobile`); Gradle reads it from the cargo registry.

Consequence: the desktop rule "talk to Rayfish via ray-proto only" cannot hold on Android.
Nestwork on Android must embed the Rayfish core.

## 2. Approach

```
android/
  rust/                 Cargo workspace of its own (not a member of the root workspace)
    Cargo.toml          [workspace.dependencies]: ray-mobile at the same tag as ray-proto
    Cargo.lock          seeded from Rayfish's own Cargo.lock at the tag
    nest-mobile/        cdylib `libnest_mobile.so`: re-exports ray-mobile's UniFFI API
    uniffi-bindgen/     host tool: Kotlin bindings from the built .so (library mode)
  app/                  Gradle module: Kotlin + Compose, package dev.nestwork.android
  build-rust.sh         cargo-ndk build + bindings, called by Gradle and CI
```

- One `.so`. `nest-mobile` links `ray-mobile` and re-exports it; UniFFI library mode makes the
  generated `ray_mobile.kt` load `nest_mobile`. Nestwork's own Rust for Android (later:
  nest-core features) goes into `nest-mobile`, beside it, in the same library.
- Its own Cargo workspace keeps the desktop build, lockfile and `scripts/check.sh` exactly as
  they are; the Rayfish core's dependency tree never enters the root `Cargo.lock`.
- UI: Kotlin + Jetpack Compose + Material 3. No webview, no Tauri mobile, no Flutter/RN.
  UniFFI calls block: the app makes every `Node` call on a background executor and pushes
  results to the UI as `StateFlow`; nothing touches `Node` on the main thread. Two lanes, one
  thread each: lifecycle calls (start, status, up, down, stop, DNS; each bounded inside
  ray-mobile) and network waits (join, wake_peer; no limit of their own), so a slow join never
  holds back a status poll or a Disconnect.
- Generated bindings are not committed: `build-rust.sh` writes them under `app/build/`.

## 3. Decisions (orchestrator, 2026-12-10; binding)

1. **Android embeds the Rayfish core** through `ray-mobile` (a git dependency at the same tag
   as `ray-proto`; `android/check-pins.sh` fails when they differ). This is the only
   exception to "talk to Rayfish via ray-proto only", and only under `android/`. Rayfish is
   still never modified.
2. **Separate Cargo workspace `android/rust/`**, with its own `[workspace.dependencies]` pins
   and lockfile. Desktop crates do not depend on it.
3. **Kotlin + Jetpack Compose**, minSdk 26, targetSdk 35, Java 17. ABIs: `arm64-v8a` (phones)
   always; `x86_64` only for an emulator build (`NEST_ANDROID_ABIS`).
4. **Application id `dev.nestwork.android`** (debug: `dev.nestwork.android.dev`). It cannot
   change after a Play Store upload; until then it can.
5. **No telemetry.** Rayfish's app sends crash reports to Sentry; ours sends nothing. Logs
   follow the repo rule: never invite codes, keys, clipboard text or file contents.
6. **A0–A3 run no Nestwork engine on the phone**: the phone is a plain Rayfish member of the
   network (it shows and reaches devices; clipboard and approvals over Nestwork come with A4;
   files use Rayfish's own transfer, slice AF). Desktop Nestwork already treats a device without an engine as such.
7. Tests never need a phone, an emulator or network: Kotlin logic is plain JVM unit tests
   (`./gradlew testDebugUnitTest`); Rust logic is `cargo test` on the host. Things only a
   phone shows go to `docs/manual-tests.md`.
8. CI: one `android` job on `ubuntu-24.04` (pin check, Rust build for `aarch64-linux-android`,
   bindings, `assembleDebug`, unit tests). It does not run `scripts/check.sh`.

## 4. Slices

### A0 — Rules and skeleton (this branch)
Rules (AGENTS.md, REVIEW.md, CHANGELOG decision), `android/` workspace, `nest-mobile`,
bindings, Gradle app that starts the `Node` off the main thread and shows a first status
screen (not on a network / network name and this device's address), `android` CI job.
Done: `android/build-rust.sh` and `./gradlew assembleDebug testDebugUnitTest` pass locally
and in CI; the APK installs and opens on a phone.
Must work: first start with an empty files dir; a second `start()` (rotate the screen);
`start()` that fails or times out shows an error with Retry, not a crash or a hang; pin
check fails when the tags differ.

### A1 — Connect
VpnService, not exported (tunnel `/128`, route `200::/7`, magic DNS `200::53`, search `ray`, app itself
excluded; with Rayfish's known needs: IPv4 explicitly allowed, Magic DNS only when there is an
upstream DNS server to forward to, two IPv6 probe /128 routes on IPv4-only networks so `.ray`
AAAA lookups happen, casting/discovery apps that break behind a VPN kept out; the interface is
rebuilt when a network change alters any of these), VPN consent, foreground notification with Connect/Disconnect action, quick
settings tile, Join a network by code, Not connected screen, network change →
`network_changed()`.
Must work: consent denied; another VPN holds the slot (establish() null); revoke by the
system or another VPN; connect twice; disconnect while connecting; app killed while
connected; no network at all; bad or used invite code; airplane mode toggle.
Found while building: Android does not restart a VPN service whose process was killed
(START_STICKY is not honoured for it on Android 15, emulator); the system's Always-on VPN
setting is the supported way to keep it up, and it starts the service with the
`android.net.VpnService` action, which connects. Disconnect uses `Node.stop()` (the phone
goes offline, like Tailscale's), not `down()` (standby).

### A2 — Devices
Device list (pinned first, then online first, then by name; online dot; mesh IPv6 in the row,
`<host>.<network>.ray` on the device page), search, device detail (copy addresses, reachability
check), pin/unpin (kept in app storage), live updates while the screen shows (every 3 s, so no
pull to refresh). Not in ray-mobile v0.5.21, so moved to A4: the device's OS (desktop gets it from
its Nestwork engine), ping round-trip time and direct/relayed path (`PeerInfo` has neither;
`wake_peer` only says whether the device answered).
Must work: zero devices; one; 200 devices (no jank: stable keys); a peer name with odd
characters; a peer that goes offline while its detail shows; copy with the clipboard locked.

### AF — Files (owner decisions 2026-12-11)
Send and receive files like desktop F-2, over Rayfish's own file transfer, which ray-mobile
v0.5.21 already exposes (`send_file`, `watch_files`, `list_file_offers`, `accept_file_offer`,
`reject_file_offer`, `list_transfers`, `cancel_transfer`). No Nestwork engine needed.
- **Send = the Android share sheet only** (owner): `ShareActivity`, exported, filters
  `SEND`/`SEND_MULTIPLE` for any type. It takes only `content://` streams from another app
  (never `file://` or our own provider: a hostile app must not make us send our own files),
  copies each into `cache/send/<random>/<cleaned name>`, calls `send_file(path, nodeId)` and
  deletes the copy (Rayfish copies the file into its store: iroh-blobs `ImportMode::Copy`).
  Device choice: devices on the phone's networks, online first. Not connected: says so, with
  a button that opens Nestwork to connect. No file picker: no permission either way, the share
  sheet covers it; a picker can come later.
- **Receive like desktop** (owner): every offer is accepted on its own unless "Require
  approval" is on (off by default). Owner: **no file-type exceptions** (desktop's `needs_ok`
  list is not used; `.apk` installs still need Android's own consent). Limits as desktop: 2
  receives at once, each offer tried once per run (a failure waits for a manual Accept, reason
  shown), 100 files per sender per hour, and free space after `3 x size` (Rayfish's store, the
  staged file, the published copy) and what running receives may still write must stay above
  1 GiB (desktop: 2 GiB, 2x; a phone has less room). Only while connected (the VPN service
  runs the receiver; `watch_files` pushes changes, nothing polls).
- **Saved to Downloads/Nestwork**: accepted into `incoming/<offer id>/` in the app's own external folder (Rayfish names the file with a hard link, which private app storage refuses with EACCES; it falls back to a rename only on EPERM, which shared storage answers),
  then published with MediaStore (`Download/Nestwork`, API 29+) or to the app's own
  `Download/Nestwork` folder on external storage (API 26–28, no permission; opened through a
  non-exported FileProvider), and the staged copy deleted. No storage permission at all.
- **Notifications** (channel "Files"): a progress one per transfer with Cancel; "Received
  <file> from <device>" with Open; with approval on, an offer with Accept / Decline (actions go
  to the non-exported VPN service).
- **Files screen**: approval switch, waiting offers, in progress (Cancel), the last 20 received
  (tap = open). Policy and lists are plain Kotlin with JVM tests.
- Also: a device with no live link (`Idle`, desktop "unknown") shows as idle, not as connected.
Must work: share 0 / 1 / many items; a `file://` or own-provider URI (refused); a name with
`/`, control or bidi characters; share while not connected; peer offline (Rayfish queues the
offer); 3 offers at once (2 run, 1 waits); one sender past 100/hour; not enough space; a
failed accept; approval on, then Accept and Decline from the notification; cancel a receive;
two files with the same name; disconnect during a receive; API 26–28 and 29+ save paths.

### A3 — Add a device and polish
Scan an invite QR code (camera permission asked only then), create an invite on a
coordinator network, R8 + Baseline Profile, app icon, dark mode and dynamic color, release
signing (keystore outside the repo), APK in GitHub releases.
Must work: camera denied; QR that is not an invite; cold start under 500 ms on a mid phone.

### A4 — Nestwork engine on the phone (separate plan first)
nest-core built for Android inside `nest-mobile` (identity, link, approvals, clipboard,
files). Needs its own plan: control boundary, background limits, storage paths.

## 5. Risks

- The lockfile is ours, not Rayfish's: a dependency can resolve to a version Rayfish never
  built with. Seeding from Rayfish's `Cargo.lock` and `--locked` in CI keep them equal.
- Build time and disk: the Rayfish core cross-compile is ~5–10 min cold and ~5 GB of
  `android/rust/target`. CI caches it.
- Android kills background apps; the VpnService must run as a foreground service, and the
  core must survive the activity being destroyed (A1).
- Battery: the UI polls `status()` only while a screen shows; the service never polls.
- A Rayfish tag bump now also means rebuilding Android and checking `ray-mobile` API changes.
