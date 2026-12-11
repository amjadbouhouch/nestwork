# Review guide

## Review settings
- Security pass on High: on — High paths touch auth, keys, terminal access and a local socket boundary.
- Nit cap: 5 — keep reviews on substance; style is enforced by fmt and clippy `-D warnings`.
- Incident log: off.

## High paths
A change to any of these is reviewed as High, whatever the slice tier.

| Path | Why |
|---|---|
| `crates/nest-core/src/ray/mutate.rs` | sends invites, SSH grants and firewall changes with operator rights |
| `crates/nest-core/src/ray/mutate/**` | gives another device the network key (Rayfish `AdminAdd`), which cannot be undone; picks the device by its mesh address (C-1) |
| `crates/nest-core/src/ssh/**` | host-key trust and SSH auth |
| `crates/nest-core/src/term.rs` | remote shell = full control of a machine |
| `crates/nest-core/src/forward.rs` | opens local listeners into remote services |
| `crates/nest-core/src/identity.rs` | private key storage |
| `crates/nest-core/src/identity/winacl.rs` | unsafe code (Windows): creates private dirs/files with a DACL, reads it back; reads a volume's free space (F-2) |
| `crates/nest-core/src/identity/acl.rs` | decides whether a Windows DACL is private (0600/0700 twin); parses OS bytes |
| `crates/nest-core/src/approvals.rs` | who may use clipboard and services |
| `crates/nest-core/src/link/**` | engine-to-engine auth; parses hostile input |
| `crates/nest-core/src/control/**` | local control boundary |
| `crates/nest-core/src/clip/concealed.rs` | unsafe code (macOS pasteboard); password-manager skip |
| `crates/nest-app/src/menu_switch.rs` | unsafe code (macOS AppKit): the menu's switch row view, a notification observer and the switch's target (one, never freed); runs the Connected toggle and starts the idle checks when the menu opens; every AppKit-called entry is panic-free (`try_borrow`) |
| `crates/nest-app/src/agents_windows.rs` | writes the user's Run value (what Windows starts at sign-in); must never change or remove a value Nestwork did not write |
| `crates/nest-core/src/ray/transfer.rs` | sends local files to peers with operator rights; accepts peer files into the user's Downloads; parses peer-supplied file names (F-1); cancels sends (F-2) and stops receives (F-3) |
| `crates/nest-core/src/ray/receive.rs`, `crates/nest-core/src/ray/receive/**` | accepts peer files into Downloads without a click unless Require approval is on (F-2): the settings file (private, fail closed when refused), the free-space margin, each offer tried once, marking every accepted file as downloaded (quarantine / Zone.Identifier); F-3: queued offers, and a canceled receive's offer rejected and never accepted on its own again (`receive/cancel.rs`: offers like it held from before the stop until 5 minutes after; the offer picked only once the receive stopped, lowest id, never one another cancel took; `files-canceled.toml`, private, kept across restarts, matched by id + sender + name + size; a queued offer's Cancel marks it before the reject) |
| `crates/nest-ui/src/view/main_window/files.rs` | holds dropped file paths (never from the page) and decides which offer ids the window may accept or reject, which transfers it may cancel (sends; F-3: receives, and queued offers as a reject), and which received file "Show in folder" may select (F-1, F-2); cleans peer file names |
| `crates/nest-core/src/clip/sync.rs` | moves possibly-secret text between machines |
| `crates/nest-cli/src/cmd/shell.rs` | raw terminal mode and escape handling |
| `Cargo.toml` | dependency pins (supply chain: `ray-proto` git tag, Tauri, qrcode) |
| `crates/nest-ui/src/install.rs` | the script root runs; pinned Rayfish binary hashes |
| `crates/nest-app/src/privileged.rs` | runs that script with administrator privileges |
| `crates/nest-core/src/services/bridge.rs`, `crates/nest-core/src/services/bridge/run.rs`, `crates/nest-core/src/services/bridge/winfw.rs` | Windows IPv4 bridge: listens on the mesh address and passes connections on to local programs; must never expose a loopback-only program, listen off the mesh address, bridge on a closed network, or pass on a program Windows Firewall blocks on a Private network (or while its rules are unknown) |
| `crates/nest-core/src/services/host_fw.rs` | the Windows firewall-rule scripts an elevated PowerShell runs (user, `install.ps1`); spawns read-only checks |
| `crates/nest-core/examples/windows_rule_*.rs` | print those scripts for the installer |
| `crates/nest-app/src/commands/**` | webview → Rust boundary (invite codes, approvals) |
| `crates/nest-app/build.rs` | `APP_COMMANDS`: which commands need a capability grant |
| `crates/nest-app/tauri.conf.json` | CSP, local-only frontend |
| `crates/nest-app/capabilities/**` | what each window may call |
| `android/rust/Cargo.toml`, `android/rust/Cargo.lock` | Android supply chain: `ray-mobile` git tag (must equal `ray-proto`'s), UniFFI; the Rayfish core runs inside the app |
| `android/app/build.gradle.kts` | Android dependencies (exact versions), signing, minify, what goes into the APK |
| `android/app/src/main/AndroidManifest.xml` | permissions and exported components (only the launcher and the tile, behind BIND_QUICK_SETTINGS_TILE; the VpnService not exported, behind BIND_VPN_SERVICE) |
| `android/app/src/main/java/dev/nestwork/android/vpn/**` | the VPN tunnel: routes, DNS, which apps go through it; foreground service lifecycle |
| `.github/workflows/**` | CI and release jobs: token permissions, what gets built and published |
| `scripts/release.sh` | makes release tags; checks version and CHANGELOG before a release |
| `scripts/release-steps.sh` | release.yml's verify checks (version, main, CHANGELOG, Rayfish pins vs sidecars, CI) and the draft-release replacement (runs with write token) |
| `scripts/package-release.sh` | what goes into each release archive |
| `scripts/install.sh.in` | install script users run on macOS/Linux (optional sudo); pinned hashes |
| `scripts/install.ps1.in` | install script users run on Windows; pinned hashes; launches the elevated script; writes and removes the user's Run value (must never change one Nestwork did not write) and the Start menu shortcut |
| `crates/nest-ui/src/install/rayfish_windows.ps1` | the script an Administrator runs on Windows (`install.ps1 -WithRayfish`); pinned MSI hash |

## What broken means here
- A peer, local user or program gets access it was not granted: a shell, files, clipboard text, a port, or engine control without approval or the right uid.
- A secret leaves where it belongs: invite codes, keys, clipboard text or file contents in logs, errors, other users' reach, or files not 0600.
- Trust is skipped: a changed host key or unknown engine key is accepted, or a symlinked path is followed into a secret file.
- Hostile input (daemon reply, link frame, SFTP name) causes a panic, a hang without timeout, or unbounded memory.
- The terminal is left in raw mode, or a command reports success when it failed.
- Root runs anything not verified against the pinned hash, or anything user-controlled besides the numeric uid. On Windows: the elevated `rayfish_windows.ps1` gets anything besides a validated SID, one fixed mode word and nest-core's fixed `WINDOWS_RULE_SCRIPT`, loads a module or command from a user-writable folder (its first lines after `param` pin `PSModulePath` and `Path`), or runs anything not verified against the pinned MSI hash.
- The webview can call more than the typed commands granted to its window, or loads remote content.
- Android: another app can start, stop or bind a Nestwork component; the tunnel routes more than `200::/7` (plus the IPv6 probe routes) or captures Nestwork's own traffic; a `Node` call runs on the main thread or waits without a limit; anything is sent off the device besides the mesh (telemetry, crash upload).

## Checked every time
Each line is a finding that repeated across tasks; reviewers check it on every diff.
- **Test doubles are as strict as the real system.** `fake_ray` and the test SSH server must reject and behave like Rayfish v0.5.21 for every field and message the change uses (cite the Rayfish source line). A test that passes only because the fake is lenient is a missing test. (NW-4 ping peer field, NW-6 exit-signal)
- **Every network wait has a deadline**, after connect too: channel opens, requests, reads, exec. (NW-6)
- **No peer-supplied text inside a command the user may paste.** Hostnames, network names and claimed ids go in quoted labels; command hints use validated endpoint ids or fingerprints. (NW-6)
- **Secret files are opened, not just checked:** `O_NOFOLLOW` plus a (dev, ino) re-check after open; never check-then-open by path. (NW-8)
- **Nothing waits without a limit after a deadline fires:** after a timeout or kill, joins, pipe reads and slot/lock releases are bounded too (a leftover child can hold a pipe; a freed slot is released after EOF, not when the reply returns). (NW-21 slot race, NW-23 launchctl stderr join, NW-29)
- **Timing and concurrency tests assert something that can fail**, with margin for a loaded machine. (NW-3, NW-8)
