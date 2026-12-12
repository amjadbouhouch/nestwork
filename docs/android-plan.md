# Android app plan (NW-A)

Goal: a small, fast Android app for Nestwork that works like Tailscale's: one Connect switch, a
persistent notification with Connect/Disconnect, a quick settings tile, a device list (pinned
first, online dot, mesh address), device details (copy addresses, ping, direct or relayed),
and Add a device by invite code or QR code.

The decisions in §3 are binding for every Android slice (like headless-core-plan.md §11).

## 1. Findings (Rayfish v0.5.21, the pinned tag)

- Rayfish ships its own Android app: `android/` (Kotlin + Jetpack Compose, minSdk 26,
  targetSdk 35) over `ray-mobile/`, a UniFFI 0.29 wrapper of the Rayfish core
  (`rayfish` with `default-features = false`: no desktop daemon, SSH server or TUN device).
  It is MPL-2.0: we read it to see how the API is used, and we copy no Kotlin from it.
- `ray-mobile` exposes one process-wide `Node` object: `new(config_dir)`, `start()`,
  `join(code)`, `create(name)`, `invite(network)`, `status()`, `up(tun_fd)`, `down()`,
  `stop()`, `set_dns_upstreams()`, `network_changed()`, `wake_peer()`, join requests,
  file offers, firewall (`ray-mobile/src/lib.rs`). The core runs inside the app process.
  There is no IPC socket and no daemon.
- Android allows one VPN at a time (`VpnService.Builder.establish()` takes the single
  slot). Rayfish's app keeps its VpnService unexported (`AndroidManifest.xml`,
  `android:exported="false"`), so no other app can drive it.
- The mesh is IPv6 only: the tunnel gets the node's `/128` in `200::/7`, magic DNS at
  `200::53`, search domain `ray`, MTU 1500 (`RayfishVpnService.kt:419-427`).
- `ray-mobile` needs one JNI call at startup (`Java_xyz_rayfish_android_RustlsInit_nativeInit`,
  `ray-mobile/src/lib.rs:42`) so that iroh's TLS uses Android's trust store and its DNS reads
  the system servers. So our app must have the Kotlin class `xyz.rayfish.android.RustlsInit`
  under that exact name, and it must load our `.so` once with `System.loadLibrary`.
- `rustls-platform-verifier` ships its Kotlin AAR inside its crate (`maven/` folder,
  version `=0.7.0` pinned by `ray-mobile`). Gradle reads it from the cargo registry.

So the desktop rule "talk to Rayfish via ray-proto only" cannot hold on Android: Nestwork on
Android must embed the Rayfish core.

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

- One `.so`. `nest-mobile` links `ray-mobile` and re-exports it. UniFFI library mode makes the
  generated `ray_mobile.kt` load `nest_mobile`. Nestwork's own Rust for Android (later:
  nest-core features) goes into `nest-mobile`, in the same library.
- A separate Cargo workspace leaves the desktop build, lockfile and `scripts/check.sh`
  unchanged. The Rayfish core's dependency tree never enters the root `Cargo.lock`.
- UI: Kotlin + Jetpack Compose + Material 3. No webview, no Tauri mobile, no Flutter/RN.
  UniFFI calls block, so the app makes every `Node` call on a background executor and pushes
  results to the UI as `StateFlow`. Nothing touches `Node` on the main thread. There are two
  lanes, one thread each: lifecycle calls (start, status, up, down, stop, DNS; ray-mobile
  bounds each one) and network waits (join, wake_peer; no limit of their own). A slow join
  then never holds back a status poll or a Disconnect.
- Generated bindings are not committed: `build-rust.sh` writes them under `app/build/`.

## 3. Decisions (orchestrator, 2026-12-10; binding)

1. Android embeds the Rayfish core through `ray-mobile` (a git dependency at the same tag
   as `ray-proto`; `android/check-pins.sh` fails when they differ). This is the only
   exception to "talk to Rayfish via ray-proto only", and only under `android/`. Rayfish is
   still never modified.
2. Separate Cargo workspace `android/rust/`, with its own `[workspace.dependencies]` pins
   and lockfile. Desktop crates do not depend on it.
3. Kotlin + Jetpack Compose, minSdk 26, targetSdk 35, Java 17. ABIs: `arm64-v8a` (phones)
   always; `x86_64` only for an emulator build (`NEST_ANDROID_ABIS`).
4. Application id `dev.nestwork.android` (debug: `dev.nestwork.android.dev`). It cannot
   change after a Play Store upload; until then it can.
5. No telemetry. Rayfish's app sends crash reports to Sentry; ours sends nothing. Logs
   follow the repo rule: never invite codes, keys, clipboard text or file contents.
6. A0 to A3 run no Nestwork engine on the phone. The phone is a plain Rayfish member of the
   network: it shows and reaches devices. Clipboard, approvals and files over Nestwork come
   with A4. Desktop Nestwork already treats a device without an engine as such.
7. Tests never need a phone, an emulator or network. Kotlin logic is plain JVM unit tests
   (`./gradlew testDebugUnitTest`); Rust logic is `cargo test` on the host. Checks that only a
   phone can do go to `docs/manual-tests.md`.
8. CI: one `android` job on `ubuntu-24.04` (pin check, Rust build for `aarch64-linux-android`,
   bindings, `assembleDebug`, unit tests). It does not run `scripts/check.sh`.

## 4. Slices

### A0: Rules and skeleton (this branch)
Rules (AGENTS.md, REVIEW.md, CHANGELOG decision), the `android/` workspace, `nest-mobile`,
bindings, a Gradle app that starts the `Node` off the main thread and shows a first status
screen (not on a network / network name and this device's address), and the `android` CI job.
Done: `android/build-rust.sh` and `./gradlew assembleDebug testDebugUnitTest` pass locally
and in CI; the APK installs and opens on a phone.
Must work: first start with an empty files dir; a second `start()` (rotate the screen);
a `start()` that fails or times out shows an error with Retry, not a crash or a hang; the pin
check fails when the tags differ.

### A1: Connect
- VpnService, not exported: tunnel `/128`, route `200::/7`, magic DNS `200::53`, search `ray`,
  the app itself excluded. It also covers Rayfish's known needs: IPv4 explicitly allowed;
  Magic DNS only when there is an upstream DNS server to forward to; two IPv6 probe /128
  routes on IPv4-only networks so that `.ray` AAAA lookups happen; casting and discovery apps
  that break behind a VPN kept out. The interface is rebuilt when a network change alters any
  of these.
- VPN consent, a foreground notification with a Connect/Disconnect action, the quick settings
  tile, Join a network by code, the Not connected screen, and network change calls
  `network_changed()`.

Must work: consent denied; another VPN holds the slot (establish() null); revoke by the
system or another VPN; connect twice; disconnect while connecting; app killed while
connected; no network at all; bad or used invite code; airplane mode toggle.

Found while building: Android does not restart a VPN service whose process was killed
(START_STICKY is not honoured for it on Android 15, emulator). The system's Always-on VPN
setting is the supported way to keep it up. It starts the service with the
`android.net.VpnService` action, which connects. Disconnect uses `Node.stop()` (the phone
goes offline, as with Tailscale), not `down()` (standby).

### A2: Devices
Device list (pinned first, then online first, then by name; online dot; mesh IPv6 in the row,
`<host>.<network>.ray` on the device page), search, device detail (copy addresses, reachability
check), pin/unpin (kept in app storage), live updates while the screen shows (every 3 s, so no
pull to refresh). Moved to A4 because ray-mobile v0.5.21 lacks them: the device's OS (desktop
gets it from the device's Nestwork engine), ping round-trip time and the direct/relayed path
(`PeerInfo` has neither; `wake_peer` only says whether the device answered).
Must work: zero devices; one; 200 devices (no jank: stable keys); a peer name with odd
characters; a peer that goes offline while its detail shows; copy with the clipboard locked.

### A3: Add a device and polish
Scan an invite QR code (the app asks for camera permission only then), create an invite on a
coordinator network, R8 + Baseline Profile, app icon, dark mode and dynamic color, release
signing (keystore outside the repo), APK in GitHub releases.
Must work: camera denied; a QR that is not an invite; cold start under 500 ms on a mid-range
phone.

### A4: Nestwork engine on the phone (separate plan first)
nest-core built for Android inside `nest-mobile` (identity, link, approvals, clipboard,
files). It needs its own plan: control boundary, background limits, storage paths.

## 5. Risks

- The lockfile is ours, not Rayfish's, so a dependency can resolve to a version Rayfish never
  built with. Seeding from Rayfish's `Cargo.lock` and `--locked` in CI keep them equal.
- Build time and disk: the Rayfish core cross-compile takes ~5 to 10 min cold and fills ~5 GB
  of `android/rust/target`. CI caches it.
- Android kills background apps. The VpnService must run as a foreground service, and the
  core must survive the activity being destroyed (A1).
- Battery: the UI polls `status()` only while a screen shows; the service never polls.
- A Rayfish tag bump now also means rebuilding Android and checking `ray-mobile` for API
  changes.
