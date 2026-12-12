# Nestwork cross-platform v1: releases, install scripts, Windows and Linux desktop (plan, apm NW-31)

Planner: design sub-agent, 2026-12-07, at `main` 5c6e477 (pre-rewrite id). Read-only plan; decisions in §10.
Rayfish source: clone https://github.com/rayfish/rayfish at tag v0.5.21 (the ray-proto pin). Paths marked `rf:` are in that clone.

## 1. Findings

Sources: repo grep (`main` 5c6e477), the Rayfish v0.5.21 clone, the GitHub release API for rayfish v0.5.21
(2026-12-07), the crates.io API and crate sources unpacked in `/tmp/xplat-crates` (2026-12-07). Context7 MCP was
not connected; crate facts come from crates.io and the crate sources at the named versions. A worker re-checks API
names against docs.rs for the pinned version.

### 1.1 Rayfish per OS (what Nestwork must install, detect and talk to)

Release assets v0.5.21 (gh API): `ray-macos-{aarch64,x86_64}`, `ray-linux-{x86_64,aarch64}` (glibc),
`ray-linux-{x86_64,aarch64}-musl`, `ray-windows-x86_64.msi`, `ray-windows-aarch64.exe` (bare exe, no MSI), DMGs,
APK. Every asset has a `<asset>.sha256` sidecar (`<hex>  <name>`) from the same origin; the MSI also has
`.msi.version` (`0.5.21`). `rf:src/update.rs:37-62` fixes the names (`ray-<os>-<arch>[-musl]`; Windows only
`ray-windows-x86_64.msi`). Sidecar values fetched 2026-12-07. Pin these next to the 2 macOS pins already in
`crates/nest-ui/src/install.rs:57,60`:

| Asset | SHA-256 |
|---|---|
| ray-linux-x86_64 | `b5655879080499b9b31ab9b65f2ebcd11676c023626b070679e7c8c09b58b3dd` |
| ray-linux-aarch64 | `bdf6205016acc4af3cc91f5f87c881d659b07bcca552484ad9581027db412c61` |
| ray-linux-x86_64-musl | `82a18d9d0cbf1b48417ec48c3c8a9487336429eb65d3c42535927cdafdccb4b4` |
| ray-linux-aarch64-musl | `49e0e1282918b1ddccb3f8afd86c146d22a1ac14fc4467f85772a174328e75b2` |
| ray-windows-x86_64.msi | `addfd26108a8e2bd9f8931e3a0956e50ed465d1727b967fddd26e32717a13d50` |
| ray-windows-aarch64.exe | `ccaa22bd200a689b93899632365ad66432f0d62b1f903aea10ae38e058c0ebeb` |

Rayfish's own installers check only the same-origin sidecar (`rf:install.ps1:80-102`, `rf:install.sh:112-126`)
and allow `RAY_SKIP_VERIFY=1` (`rf:install.ps1:11,85-88`). Nestwork keeps its rule: hashes are pinned in source,
never taken from the sidecar.

Linux:
- Socket `/var/run/rayfish/rayfish.sock` (`rf:ray-proto/src/ipc.rs:1904-1915`); nest-core already knows it
  (`crates/nest-core/src/ray/client.rs:373`).
- `ray install`/`ray up` as root write a unit for the detected init: systemd if `/run/systemd/system` is a dir,
  else OpenRC, else SysV (`rf:src/init_system.rs:47-60`). Unit `/etc/systemd/system/rayfish.service` (`:31`),
  template `rf:contrib/rayfish.service` (`ExecStart=/usr/local/bin/ray daemon`, `Restart=on-failure`), with
  `/usr/local/bin/ray` replaced by the running exe (`rf:src/init_system.rs:29,112-126`). As with the macOS plist,
  the unit points at whatever `ray` ran it, so install to a root-owned path first, then run it from there.
  OpenRC/SysV do not restart a dead daemon (`rf:src/cli/service.rs:233-239`). Creates group `rayfish` (`:43-60`).
- Operator: granted only to `$SUDO_USER` (`rf:src/cli/service.rs:312-333`). `pkexec` sets `PKEXEC_UID`, not
  `SUDO_USER`, so the privileged script must run `ray set-operator <uid>` itself (as macOS does today;
  `SetOperator` is root-only, `rf:src/daemon/ipc_dispatch.rs:80-86`).
- glibc floor of the gnu build: the glibc of ubuntu-22.04 (2.35). `install.sh` switches to `-musl` on musl distros
  or older glibc (`rf:install.sh:48-80,166-175`). Nestwork's installer must make the same choice and pin both hashes.
- `ray rootless` (Linux only, `rf:src/cli/args.rs:175-190`): SOCKS/HTTP proxy mesh without TUN or root. Out of
  scope (no mesh IPv6 on the host); docs mention it only.

Windows:
- Service `rayfish`, `LocalSystem`, auto-start, installed only by the x64 MSI (`rf:wix/main.wxs:57-68`). Install dir
  `%ProgramFiles%\Rayfish` (`:44`), added to the machine PATH (`:72`); release identity in `HKLM\Software\Rayfish`
  (`:82-84`). Silent install = `msiexec /i <msi> /qn /norestart`, exit 0 or 3010 (`rf:install.ps1:125-132`). Needs
  an elevated Administrator (`rf:install.ps1:50-56`).
- ARM64: no MSI. Bare `ray.exe` + a pinned, Authenticode-checked Wintun DLL beside it + machine PATH, then
  `ray install` registers the service (`rf:install.ps1:13-25,136-180`). The release MSI is unsigned unless a
  signing tool is passed (`rf:scripts/build-windows-msi.ps1:22-36`); the bare arm64 exe is unsigned
  (`rf:install.ps1:175-176`).
- IPC: named pipe `\\.\pipe\rayfish`, hard-coded in the Windows `connect()` (it ignores `set_socket_path`). It
  retries a busy pipe for 5 s, then checks that the pipe owner is LocalSystem `S-1-5-18` via `GetSecurityInfo`
  (`rf:ray-proto/src/ipc.rs:1941-2054`). That check needs `unsafe` FFI; ray-proto already does it and exposes it
  only through `ray_proto::ipc::connect()`.
- Pipe DACL: `O:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)` + `(A;;GA;;;<operator SID>)`
  (`rf:src/windows_security.rs:196-230`). Every authenticated user may open and read it; mutations need
  LocalSystem, an elevated Administrator, or the exact operator SID (`rf:src/daemon/ipc_dispatch.rs:118-120`,
  `rf:src/windows_security.rs:186-190`).
- Operator on Windows: no `SetOperator` over IPC (`rf:src/daemon/ipc_dispatch.rs:80-98`). `ray set-operator
  <account>` from an elevated process writes the SID itself and restarts the service (`rf:src/main.rs:637-649`,
  `rf:src/windows_service.rs:89-115`; account resolved with `LookupAccountNameW`, groups refused,
  `rf:src/windows_identity.rs:201,306`). An elevated `ray up`/`ray install` claims the operator for the elevated
  token's user (`rf:src/cli/service.rs:356-372`, `rf:src/windows_service.rs:83-85`). The MSI starts the service
  without running `ray install`, so after an MSI install no operator is set.
  ⚠ For a standard user, UAC asks for an admin's credentials and the elevated process runs as that admin, so
  "claim the elevated user" picks the wrong account. Nestwork must pass the real user's SID to the elevated script
  and run `ray set-operator <that account>` explicitly.
- Mesh SSH server on Windows = `src/ssh_windows.rs` (`rf:src/lib.rs:128-133`; the Unix server `src/ssh.rs` is
  `#![cfg(unix)]`). It runs commands as `powershell.exe … -EncodedCommand <base64 UTF-16LE>` with UTF-8 console
  setup (`rf:src/ssh_windows/process.rs:770-792`). It supports `session`, `direct-tcpip` (connects from the service
  to any `host:port`, `rf:src/ssh_windows.rs:573-610`) and `tcpip-forward`, but not `direct-streamlocal`. So
  nest-link cannot reach a Windows engine over its current transport (headless-core-plan §2: peers open
  `direct-streamlocal` to `~/.nestwork/run/link.sock`). See 2.4.
- SFTP helper `%windir%\System32\OpenSSH\sftp-server.exe` (docs/windows-peer-setup.md §3); Windows paths over SFTP
  look like `/C:/Users/x` (docs/windows-peer-test.md check 8).

macOS: unchanged from plan-menubar §1.1 (standalone daemon, osascript, Rayfish.app mode).

### 1.2 Nestwork code that is Unix-only today (grep of `crates/`, non-test code first)

| Where | Unix-only thing | Windows plan |
|---|---|---|
| `nest-core/src/control/server.rs:27,33,52,77,110,215-317` | `UnixListener`/`UnixStream`, `peer_cred().uid()`, socket file probe/remove, `FileTypeExt`, `PermissionsExt` | Named pipe server (2.3); boundary = DACL (no uid compare); a trait/enum over both transports keeps `accept_loop`, caps and timeouts shared. |
| `nest-core/src/control/client.rs:10,14,61-102,347` | `UnixStream::connect`, `peer_cred` of server | Pipe client: read `run/control.pipe`, open, check `server_process_id() == pid` from the file. |
| `nest-core/src/identity.rs:300-351` (`private_fs`) + `approvals.rs:38`, `ssh/hostkeys.rs`, `clip/sync.rs` | `O_NOFOLLOW` via `custom_flags`, `mode()` 0600/0700 checks, `uid()` owner checks, `(dev, ino)` compare, `DirBuilderExt::mode`, `rustix::process::getuid` | Windows variant of `private_fs`: open with `FILE_FLAG_OPEN_REPARSE_POINT` (std `OpenOptionsExt::custom_flags`, safe), refuse any reparse point (std `FileType::is_symlink` covers symlinks and junctions), same-object check with `same-file` `Handle` (volume serial + file index), no mode bits; boundary = home inside `%USERPROFILE%` (2.3, Q3). |
| `nest-core/src/ray/client.rs:17,134-157`, `ray/mutate.rs:23,30,332-382` | `UnixStream` to the daemon, socket owner uid 0 check, `peer_cred` | Windows: production uses `ray_proto::ipc::connect()` inside a `tokio::time::timeout`; it hard-codes the pipe and checks the LocalSystem owner, with ray-proto's unsafe, not ours. Tests: own `NamedPipeClient` to a fake pipe under the existing `test-boundary` feature. The AGENTS.md rule "Never call ray_proto::ipc::connect" needs a Windows exception (6). |
| `nest-core/src/term.rs:389-391,489-503` | Unix signal numbers (Linux vs BSD) | The numbers describe the remote signal for `exit 128+n`; local Windows has no SIGHUP/TERM. Keep the table; `cfg(windows)` uses the Linux numbering (the remote peer is what matters). Document it. |
| `nest-core/src/forward.rs:225-229` | `EAFNOSUPPORT` 97/47 | Add `cfg(windows)` `WSAEAFNOSUPPORT = 10047`. |
| `nest-core/src/clip/arboard_backend.rs:77-82`, `clip/concealed.rs:64-101` | macOS concealed marker; Linux path | Windows: `clipboard-win` 5.5.0 (already in the Windows tree via arboard) has safe fns `raw::register_format("ExcludeClipboardContentFromMonitorProcessing")`/`"CanIncludeInClipboardHistory"`, `raw::is_format_avail` and `raw::seq_num`, so no new unsafe. Writes use arboard 3.7.0 `SetExtWindows::exclude_from_history/monitoring/cloud` (`arboard-3.7.0/src/platform/windows.rs:659-706`). |
| `nest-cli/src/cmd/{daemon,session,shell}.rs`, `cmd/forward.rs:68`, `nest-app/src/headless.rs:19` | `tokio::signal::unix` | `tokio::signal::windows::{ctrl_c, ctrl_break, ctrl_close, ctrl_shutdown}`. |
| `nest-cli/src/cmd/shell.rs:49-58` | crossterm raw mode + SIGWINCH resize | Raw mode works on Windows, but raw console input gives no VT escape sequences (arrows, F-keys) without `ENABLE_VIRTUAL_TERMINAL_INPUT`; crossterm does not set it, and `SetConsoleMode` is an `unsafe fn`. Plan: read `crossterm::event` (`event-stream` feature), encode keys to xterm bytes in a pure, OS-independent, tested function; resize from `Event::Resize`. |
| `nest-cli/src/cmd/exec.rs:138` (test), `nest-ui/src/agents.rs:467` | `OsStringExt`/`OsStrExt` | Tests only / macOS plist code: cfg-gate. |
| `nest-ui/src/setup.rs:21`, `nest-ui/src/install.rs`, `nest-app/src/{agents,privileged,main}.rs` | macOS facts, osascript, LaunchAgents | Per-OS modules (2.5). |
| `nest-app/Cargo.toml` | every Tauri dep under `cfg(target_os = "macos")`; non-macOS stub exits 2 | Widen per OS when that OS's app slice lands (2.5). |
| Tests: `nest-core/tests/{engine,engine_view,clip,term,ssh_connect,ray_*,files}.rs`, `nest-testkit/src/{fake_ray,ssh_server,two_engines}.rs`, `nest-cli/tests/*` | Unix sockets, `symlink`, `PermissionsExt`, `/bin/sh` fakes | fake_ray and two_engines get a pipe/TCP transport on Windows; symlink tests run on Windows CI (runners are admin, symlinks allowed); `/bin/sh` script tests stay `cfg(unix)`; PowerShell script tests get `cfg(windows)` twins. |

Not Unix-specific (verified): `InstanceLock` uses std `File::try_lock` (`control/server.rs:172-200`, std ≥1.89,
cross-platform). `Paths::from_env` uses `std::env::home_dir()` (`config.rs:34`), which is `%USERPROFILE%` on
Windows. russh 0.66.1 with `ring` is pure Rust (builds on MSVC; ring needs no C toolchain beyond the MSVC/clang the
runner has). `listeners` 0.6.1, `arboard` 3.7.0 and `crossterm` 0.29 support Windows.

`cargo tree -p nest-core --target x86_64-pc-windows-msvc` resolves today (ray-proto, russh, arboard →
clipboard-win 5.5.0, windows 0.62.2, tokio 1.54.1), but nest-core does not compile on Windows: it uses `rustix` with
the `process` feature for `getuid` (no Windows impl) and imports `std::os::unix` unconditionally.

### 1.3 Windows boundary: what can be done without `unsafe` (AGENTS.md denies it except clip/concealed.rs)

| Need | Safe route found | Evidence |
|---|---|---|
| Control pipe with a per-user DACL | `interprocess` 2.4.11 (0BSD/Apache-2.0, MSRV 1.75, updated 2026-11-30, 5.4 M recent downloads): `PipeListenerOptions { security_descriptor: Some(SecurityDescriptor::deserialize(sddl)?) , .. }`, a safe constructor from SDDL; first instance created with `FILE_FLAG_FIRST_PIPE_INSTANCE`; tokio feature; safe `client_process_id()`/`server_process_id()` on streams | `interprocess-2.4.11/src/os/windows/security_descriptor/owned.rs:55`, `named_pipe/listener/options.rs:20-75`, `listener/create_instance.rs:82-87`, `named_pipe/tokio/stream/impl.rs:65-75` |
| tokio's own named pipes | `tokio::net::windows::named_pipe::ServerOptions` has `first_pipe_instance` and `reject_remote_clients`, but sets a DACL only via `unsafe fn create_with_security_attributes_raw`; no server/client pid accessors | tokio 1.54 docs (recheck on docs.rs) |
| Authenticate the Rayfish pipe | Reuse `ray_proto::ipc::connect()` (its unsafe, not ours) | `rf:ray-proto/src/ipc.rs:1941-1970` |
| Authenticate our own engine pipe (squatting) | Pipe name random per engine start, written with the engine pid into `run/control.pipe` inside the private home; the client compares `server_process_id()` with that pid | Other users cannot read the home, so they cannot learn the name before the engine creates it; first-instance flag + DACL stop extra instances |
| Current user SID (for the DACL) | `C:\Windows\System32\whoami.exe /user /fo csv /nh` once at engine start (absolute path, output capped), or SDDL alias `OW` (owner rights) if a Windows CI test proves it grants the owner | No FFI |
| ACL-checked secret files (0600/0700 equivalent) | No safe, maintained crate: `windows-acl` 0.3.0 (2021-01) and `windows-permissions` 0.2.4 (2021-06) are both unmaintained; `windows`/`windows-sys` calls are `unsafe fn` | crates.io API 2026-12-07 |
| Refuse symlinks/junctions, open without following | std `custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)` + `FileType::is_symlink()`; same-object check via `same-file` 1.0.6 `Handle` | std; same-file-1.0.6 |
| Windows clipboard concealed formats | `clipboard-win` 5.5.0 `raw::register_format`, `raw::is_format_avail`, `raw::seq_num` are safe fns | `clipboard-win-5.5.0/src/raw.rs:180,260,1248` |
| Per-user autostart | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` via `windows-registry` (safe API; 0.6.1 already in the Windows tree) or `reg.exe` | Task Scheduler `ONLOGON` tasks need admin; a service runs outside the user session (no clipboard) |
| UAC elevation from the app | Spawn `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe -EncodedCommand …` whose script calls `Start-Process -Verb RunAs -Wait -PassThru`, so no `ShellExecuteExW` FFI | Standard PowerShell |

Conclusion: Windows needs no new `unsafe` if the Windows secret-file boundary is "the home must be inside
`%USERPROFILE%`, whose default DACL is owner + SYSTEM + Administrators; Nestwork refuses reparse points and does
not read ACLs". Reading or setting ACLs to the strength of the Unix 0600 checks needs FFI, which means a second
unsafe exception file (Q3).

### 1.4 Tauri on Windows and Linux (locked versions: tauri 2.12.7, wry 0.57.4, tao 0.37.3, tray-icon 0.25.1, muda 0.20.0, webview2-com 0.39.1)
- Windows: creating a webview requires the WebView2 Evergreen runtime (preinstalled on Windows 11; on Windows 10 it
  comes with Edge updates and may be missing on stripped/LTSC images). The tray works without a webview. Tauri
  needs `icons/icon.ico` for the exe resource; `tauri-build` embeds a manifest (needs MSVC `rc.exe`, present on
  `windows-latest`). The GUI subsystem (`#![windows_subsystem = "windows"]`) is required to avoid a console window,
  and then `--help/--version` print nothing (attaching a console needs FFI). Left-click menu supported.
- Linux (tray-icon README, `tray-icon-0.25.1/src/lib.rs:130-216`): AppIndicator backend (GTK 3 +
  libayatana-appindicator) or KSNI (D-Bus StatusNotifierItem); one must be enabled. AppIndicator gives no tray
  click events, only a menu; the icon may not show without a menu, and the title shows only with an icon. Runtime
  libs: `libwebkit2gtk-4.1-0`, `libgtk-3-0`, `libayatana-appindicator3-1`, `libxdo3` (Debian names; webkit2gtk-4.1
  needs Ubuntu ≥ 22.04 / Debian ≥ 12 / Fedora ≥ 37). Vanilla GNOME shows no tray unless the "AppIndicator and
  KStatusNotifierItem Support" extension is enabled (Ubuntu ships it on; Fedora Workstation does not). KDE, XFCE,
  Cinnamon, MATE: OK. Wayland: fine via SNI. The menu-based design of plan-menubar fits, since it needs no click
  events.
- Versions on crates.io 2026-12-07: tauri 2.13.0 (MSRV 1.92), tray-icon 0.28.0, wry 0.58.2, ksni 0.3.8,
  libappindicator 0.10.0. We stay on the 2.12.7 pin (plan-menubar §10); the Linux and Windows backends come with it.

### 1.5 CI, toolchain, repo state
- One workflow: `.github/workflows/linux.yml` (push to main + manual; container `rust:1.97.1-bookworm`; installs
  fish/tcsh/sftp-server; `actions/cache@v4`; runs `HOME=/root scripts/check.sh`). No macOS or Windows job, no
  release workflow, no tag trigger. Actions are pinned by tag, not SHA.
- `scripts/check.sh` = unsafe guard + its self-test + fmt + clippy + test (bash). `unsafe-guard.sh` uses grep/awk
  and runs in Git Bash on Windows runners.
- Toolchain `1.97.1` (`rust-toolchain.toml`), `rust-version = "1.91"`, workspace version 0.1.0. The license field
  says `MIT OR Apache-2.0`, but the repo has no LICENSE files (needed before public binaries, plus third-party
  notices).
- `scripts/bundle-app.sh` builds `Nestwork.app` by hand (no tauri-cli) for the host arch only and ad-hoc signs it.
  It checks the `tauri.conf.json` identifier/mainBinaryName and takes the workspace version.
- Remote `origin` = `github.com/amjadbouhouch/nestwork` (private). 186 commits, one author identity.
- Public-repo scan (tracked files): no keys or tokens found by pattern. Personal/real data: the Mac's real mesh IPv6
  in `docs/windows-peer-setup-no-admin.md:16,82,139`; a real endpoint short id and the Windows account name in
  `docs/windows-peer-test.md:83, C-table row 14`; a local path in `docs/headless-core-plan.md:3` (since removed).
  All are in git history too. Mesh IPv6 is routable only inside a Rayfish network the reader is not in, so the risk
  is low. Scrubbing HEAD is cheap; a history rewrite is the user's decision (Q12).
- GitHub runners for a public repo: standard Linux x64/arm64 (`ubuntu-24.04-arm`, `ubuntu-22.04-arm`), Windows x64,
  macOS arm64 (`macos-14/15`) and Intel (`macos-15-intel`) are free. For a private repo, macOS minutes count 10× and
  Windows 2× against the plan quota (relevant only if releases start before the repo is public).

## 2. Approach and why

Order of value: (1) a tagged, checksummed release of what works today (macOS app + CLI, Linux CLI/engine) with
`install.sh`; (2) Windows CLI + engine; (3) Windows app; (4) Linux app. Each step is a usable release.

### 2.1 Releases (GitHub Actions, tag `vX.Y.Z`)

Version source of truth: root `[workspace.package] version`. `scripts/release.sh X.Y.Z` (run by the user or
orchestrator on a clean `main`) checks semver, bumps the workspace version, runs `cargo update -w` (Cargo.lock),
moves the `CHANGELOG.md` "Unreleased" section under `## vX.Y.Z — <date>`, commits `chore(release): vX.Y.Z` and
creates an annotated tag. Pushing (`git push origin main vX.Y.Z`) stays a separate, explicit step (AGENTS.md: only
the orchestrator pushes).

`.github/workflows/release.yml`, `on: push: tags: ['v*']` + `workflow_dispatch` (dry run, no publish):
```
verify ──► build (matrix, 6 jobs) ──► publish (draft release)
```
- `verify` (ubuntu): tag == `v` + workspace version (from `cargo metadata --no-deps`, not sed); the tag commit is on
  `main`; `CHANGELOG.md` has a section for it; the Rayfish pins in `nest-ui/src/install.rs` match the `ray-proto`
  tag in Cargo.toml, and every pinned hash equals the published sidecar (network is fine in the release workflow,
  never in `check.sh`); the `install.sh`/`install.ps1` templates pass lint (`sh -n`, `shellcheck`,
  PSScriptAnalyzer). It does not re-run the full test suite; `main` CI already proved the commit (verify checks
  its green CI status via `gh api`).
- `build` matrix: no cache (clean builds; a tag build must not restore caches that other refs wrote), `--locked`,
  `CARGO_INCREMENTAL=0`; `nice` is not needed on runners:

| Job | Runner | Targets | Artifact(s) |
|---|---|---|---|
| macos-arm64 | `macos-15` | aarch64-apple-darwin | `nestwork-vX.Y.Z-macos-arm64.tar.gz` = `Nestwork.app/` + `bin/nestwork` |
| macos-x64 | `macos-15` (cross) | x86_64-apple-darwin | `nestwork-vX.Y.Z-macos-x86_64.tar.gz` |
| linux-x64 | `ubuntu-22.04` | x86_64-unknown-linux-musl (CLI+engine); x86_64-unknown-linux-gnu (app, once X-L1 lands) | `nestwork-vX.Y.Z-linux-x86_64.tar.gz` = `bin/nestwork` (static) [+ `bin/nestwork-app`, `share/` .desktop + icons] |
| linux-arm64 | `ubuntu-22.04-arm` | aarch64 same as above | `nestwork-vX.Y.Z-linux-aarch64.tar.gz` |
| windows-x64 | `windows-2022` | x86_64-pc-windows-msvc | `nestwork-vX.Y.Z-windows-x86_64.zip` = `nestwork.exe` [+ `nestwork-app.exe`] |
| scripts | ubuntu | none | `install.sh`, `install.ps1` rendered with this version + the SHA-256 of every archive above |

  macOS x86_64 is cross-compiled on the arm64 runner (pure Rust + Apple SDK). No tests run for it; x86_64 tests run
  in the `macos` CI job on `macos-15-intel` only if the user wants Intel coverage (Q8). `bundle-app.sh` gains
  `--target <triple>` and `--out <dir>` (today: host arch only). The Linux CLI is musl static, so
  one file runs on every distro (Rayfish publishes musl builds for the same reason). The Linux app is glibc
  (webkit2gtk), built on 22.04: glibc 2.35 floor, same as Rayfish's gnu build.
  Windows arm64: `aarch64-pc-windows-msvc` cross-compiles cheaply on the x64 runner, but Rayfish has no arm64 MSI
  (1.1), so the app's one-prompt setup would need the bare-exe + Wintun path. Defer it (Q9). Windows on ARM runs the
  x64 build under emulation and installs Rayfish arm64 with Rayfish's own script.
- `publish` (ubuntu, `permissions: contents: write, id-token: write, attestations: write`) downloads the artifacts,
  writes `SHA256SUMS` (sha256sum format, sorted), creates GitHub artifact attestations for every file
  (`actions/attest-build-provenance`, free for public repos, verifiable with `gh attestation verify`) and creates a
  draft release (notes: the CHANGELOG section, an "Install" block, the Rayfish version). `releases/latest` moves
  only when the user publishes the draft (one click).
- All third-party actions are pinned by full commit SHA. Default `permissions: contents: read`; only `publish`
  writes.
- Time (estimate, cold, no cache): macOS job ~15-20 min (two targets, app + CLI), Linux ~8-12 min each, Windows
  ~15-25 min; wall clock ≈ 25 min. Cost: $0 once public. While private: (2×20 macOS ×10) + (25 Windows ×2) + ~30
  Linux ≈ 480 quota minutes per release (the Free plan has 2 000/month).
- Release notes and changelog: hand-written `CHANGELOG.md` (Keep a Changelog headings), no generator dependency;
  conventional commits make drafting easy.
- Third-party licenses: the release job runs `cargo about generate` (tool installed with `--locked` at a pinned
  version, not a crate dep) and puts `THIRD-PARTY-LICENSES.html` in every archive (MIT/Apache/ISC/BSD notices must
  ship with binaries). Add `LICENSE-MIT` and `LICENSE-APACHE` to the repo (the field already says
  `MIT OR Apache-2.0`).

### 2.2 Install scripts

The release job renders both scripts as release assets, with the version and archive hashes baked in:
- latest: `curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh`
- pinned: `curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/download/v0.2.0/install.sh | sh`
- Windows: `irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1 | iex`
  (pinned the same way). Options go in env vars because `iex` takes no args: `$env:NESTWORK_UNINSTALL='1'`, or
  `& ([scriptblock]::Create((irm <url>))) -Uninstall`.

A script installs only its own version (no "latest" lookup inside it), so the URL pins the version and the
baked-in hashes are the checksum source. Limit: hash and archive come from the same GitHub release, so this detects
corruption or truncation, not a compromised account. `gh attestation verify <file> --repo amjadbouhouch/nestwork`
(documented) checks Actions provenance; signing (Q10/Q11) is the stronger fix.

install.sh (macOS + Linux): POSIX sh, whole body in `main()` called on the last line (a truncated download runs
nothing). `set -eu`; `umask 022`; requires `curl` (or `wget`), `tar`, `shasum -a 256`/`sha256sum`.
`uname -s` ∈ {Darwin, Linux} and `uname -m` ∈ {arm64/aarch64, x86_64}, else it refuses with the supported list. On
macOS, `sysctl -n sysctl.proc_translated` = 1 (Rosetta shell) → use arm64. It downloads with `curl --proto '=https' --tlsv1.2 -fL` into `mktemp -d`, verifies SHA-256, extracts, then installs
per user, without sudo:

| OS | What | Where |
|---|---|---|
| macOS | `Nestwork.app` | `/Applications` if writable by the user (admin group, default), else `~/Applications`; replaced atomically (stage `.Nestwork.app.new` beside it, `mv`) |
| macOS | `nestwork` CLI | `~/.local/bin/nestwork` (created 0755); PATH hint printed; `--modify-path` appends one line to `~/.zprofile` (opt-in) |
| Linux | `nestwork` (static) | `~/.local/bin/nestwork` |
| Linux | app (after X-L) | `~/.local/lib/nestwork/nestwork-app`, `~/.local/share/applications/app.nestwork.Nestwork.desktop`, icons under `~/.local/share/icons/hicolor/`; missing runtime libs → print the `apt`/`dnf`/`pacman` line, install nothing system-wide |

Flags: `--cli-only`, `--uninstall`, `--with-rayfish` (Linux/macOS headless: installs Rayfish with the pinned hash
through `sudo`, same fixed steps as the app's root script, from the script text; the only elevated part),
`--no-start`.
Upgrade on macOS: `launchctl bootout gui/<uid>/app.nestwork.Nestwork.engine` and quit the app, swap, open the app
(it repairs/bootstraps its LaunchAgents, S-M4). On Linux, `mv` over running binaries is safe, then
`systemctl --user restart` if the unit exists. Same version: "already installed", exit 0 (idempotent). Downgrade:
allowed with a warning (state files use `#[serde(default)]`; a newer field is lost when the older version rewrites
a file). Never touches `~/.nestwork` except reading `run/` to stop the engine. Uninstall stops and removes agents/units,
the app and the CLI; keeps `~/.nestwork` unless `--purge`; never removes Rayfish (prints the command; Rayfish state
may hold a network key, plan-menubar §1.1).

install.ps1 (Windows 10 1809+/11, Windows PowerShell 5.1 and 7): `Set-StrictMode -Version Latest`,
`$ErrorActionPreference='Stop'`, TLS 1.2 forced for 5.1, arch from `RuntimeInformation::OSArchitecture` (as
`rf:install.ps1:58-68`; x64 only, ARM64 gets the x64 build with a note), `Invoke-WebRequest -UseBasicParsing` to
`$env:TEMP\nestwork-<random>`, `Get-FileHash -Algorithm SHA256` against the baked hash, `Expand-Archive`.
No admin: it installs to `%LOCALAPPDATA%\Programs\Nestwork\`, sets the user PATH via
`[Environment]::SetEnvironmentVariable('Path', …, 'User')` (dedup) and adds a Start-menu shortcut (`WScript.Shell`).
Engine autostart = `HKCU\…\Run` value `Nestwork` → `"…\nestwork-app.exe" --autostart` (after X-W3; CLI-only
before).
Upgrade: stop app and engine (`Stop-Process` on processes whose `Path` is in the install dir, current user only),
rename running exes to `*.old` (Windows allows renaming a running image), copy the new ones, delete `*.old` next
run. Refuses to run elevated for the per-user part (it would install into the admin's profile) unless `-AllUsers`
(not in v1).
WebView2 missing (registry `HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}`
and the HKCU twin): print the Microsoft Evergreen bootstrapper link. The app still installs (the tray works,
windows won't). Rayfish is left to the app's Setup (one UAC prompt); `-WithRayfish` for CLI-only users runs the
same fixed elevated script (2.6).

### 2.3 Engine on Windows (control boundary, files)

- Control socket: a named pipe via `interprocess` 2.4.11 (Windows-only dep). Name
  `\\.\pipe\nestwork-<32 hex random>`, chosen per engine start. `run/control.pipe` (written like other private
  files) = `{ name, pid }` (msgpack named map). Pipe SDDL: `O:<user SID>D:P(A;;GA;;;<user SID>)(A;;GA;;;SY)` (user
  SID from `whoami.exe /user` at start, cached; or `OW` if a Windows test proves it). First-instance flag on; remote
  clients rejected (`accept_remote: false`); instance limit 32 (= today's connection cap). Client: read
  `control.pipe`, open, require `server_process_id() == pid`, else `EngineNotRunning`. Frame caps and timeouts are
  unchanged: the transport becomes an `AsyncRead + AsyncWrite` behind a small enum, and `accept_loop` stays shared.
  Stale `control.pipe` (engine died): pipe absent → "engine not running"; pid mismatch → refused with a hint.
- Engine lock: unchanged (`File::try_lock`).
- Secret files on Windows (`identity.key`, `approvals.toml`, `known_peers.toml`): home default
  `%USERPROFILE%\.nestwork` (`home_dir()`, not roamed). Boundary (Q3, recommended option C): `NEST_HOME` on Windows
  must resolve to a path inside `%USERPROFILE%`, with no reparse points on any component (checked with
  `symlink_metadata`). Files inherit the profile DACL (owner, SYSTEM, Administrators). Opens refuse reparse points
  (`FILE_FLAG_OPEN_REPARSE_POINT` + type check) and re-check the object with `same-file`. Mode/owner checks
  become "not applicable on Windows", reason in a doc comment. Option A (an ACL-reading `unsafe` module) is
  the stronger alternative and needs a rule change.
- nest-link on Windows peers: Rayfish's Windows SSH has no `direct-streamlocal` (1.1), so a Windows engine serves
  nest-link on `127.0.0.1:<random port>` and writes `run/link.port` = `{ port, token }` (token = 32 random bytes).
  A peer SFTP-reads `<remote home>/.nestwork/run/link.port` as the login user (only that user can read it), opens
  `direct-tcpip` to `127.0.0.1:port` (Rayfish Windows connects from the service, `rf:src/ssh_windows.rs:573-610`),
  sends the token as the first frame, then runs the unchanged Ed25519 handshake. The token keeps today's property:
  only someone who can log in as that user reaches the link; other local users who find the port get nothing. The peer picks the form from the remote home path shape (`/C:/…` = Windows, from
  `canonicalize(".")`, already done and cached). Unix peers keep `direct-streamlocal` (no wire change for
  Mac/Linux). Constant-time token compare; the token rotates per engine start.
- Hosting at login: `nestwork-app.exe --engine` (GUI subsystem, so no console window), started by the tray app and
  by the HKCU Run key (via `--autostart`, which starts the engine if absent, then the tray). Windows has no
  supervisor like launchd KeepAlive, so the tray app restarts a dead engine (backoff 1 s → 60 s) when Watch fails.
  CLI-only users run `nestwork daemon` in a terminal; autostart without the app is out of v1 (documented; a
  console-subsystem exe in a Run key would flash a console window). Logs: `%LOCALAPPDATA%\Nestwork\logs\engine.log`.
- Signals: `ctrl_c`/`ctrl_break`/`ctrl_close`/`ctrl_shutdown` stop the engine cleanly.

### 2.4 Other nest-core / CLI parts on Windows
- ssh/files/forward: russh client as is; the `forward` listener binds 127.0.0.1 (no firewall prompt for loopback);
  `WSAEAFNOSUPPORT`. Host keys file: same private_fs rules.
- shell: raw mode via crossterm; input via `crossterm::event::EventStream` → `encode_key(KeyEvent) -> Vec<u8>`
  (xterm sequences; pure fn, golden tests on every OS); resize from `Event::Resize`; paste events → bytes; `~.`
  escape logic unchanged (it works on bytes). Exit codes unchanged (`exec`/`shell` 255 rule).
- exec to Windows peers (known gap, separate slice X-P): detect a Windows peer by its SFTP home shape (cached per
  endpoint id); quote argv as PowerShell `& 'a' 'b c'` (`'` → `''`). When the target is Windows, refuse args that
  contain `"` and empty args with a clear error (Windows PowerShell 5.1 mangles them when passing to native exes).
  Document `nestwork exec win1 -- powershell-command` vs Unix semantics. Independent of the Windows client work.
- Clipboard: arboard on Windows; concealed check via clipboard-win safe fns (1.2). Invite-code writes use
  `SetExtWindows::exclude_from_history().exclude_from_cloud()` (mirrors macOS ConcealedType).
- Paths in messages: `Paths` already abstracts them; hints that print `chmod 700` and similar get Windows wording.

### 2.5 App on Windows and Linux (reuse plan)

Reusable as is (pure Rust, already tested on macOS and Linux): `nest-ui::view` (MenuModel, invite, approvals views),
`nest-ui::qr`, `nest-ui::setup::flow`, `nest-app::{tray, live, actions, commands/*, windows}` logic, `ui/*`
pages. Per OS:

| Piece | macOS (today) | Windows | Linux |
|---|---|---|---|
| Setup facts (`nest-ui::setup`) | plist, Rayfish.app, socket, Status | service `rayfish` exists/running (`sc.exe query rayfish`, fixed path), `%ProgramFiles%\Rayfish\ray.exe`, pipe reachable via Status | unit file for systemd/OpenRC/SysV (`rf:src/init_system.rs:31,93`), `/usr/local/bin/ray` owner/mode chain, socket, Status |
| Privileged install (`nest-ui::install` + `nest-app::privileged`) | osascript + fixed sh | `powershell -EncodedCommand` → `Start-Process -Verb RunAs` → fixed PS script (2.6) | `pkexec /bin/sh -c <fixed script> sh <uid> <mode>`; no polkit agent → show the exact `sudo` command for a terminal (uid + mode only) |
| Autostart (`nest-ui::agents`) | LaunchAgents | HKCU Run value | XDG autostart `~/.config/autostart/app.nestwork.Nestwork.desktop` (`Exec=… --autostart`), which starts engine + tray in the graphical session (clipboard needs `DISPLAY`/`WAYLAND_DISPLAY`); headless servers: `systemd --user` unit for `nestwork daemon` written by `install.sh --service` |
| Single instance | `app.lock` | same (`File::try_lock`) | same |
| Tray | NSStatusItem template icon | colored .ico, left-click menu | AppIndicator/KSNI; no clicks; "no tray" fallback: `.desktop` launcher opens an "All devices" window (Q6) |
| Hidden from dock/taskbar | `LSUIElement` | no taskbar button for tray-only (no main window) | n/a |
| Copy concealed | ConcealedType | `exclude_from_history/cloud` | `x-kde-passwordManagerHint` via arboard Linux ext if available (else plain, documented) |

`nest-app/Cargo.toml`: Tauri deps move from `cfg(target_os = "macos")` to `cfg(any(target_os = "macos",
target_os = "windows"))` in X-W3, then add `linux` in X-L1 (the Linux CI image then installs `libwebkit2gtk-4.1-dev
libayatana-appindicator3-dev libxdo-dev libgtk-3-dev`). Until then the stub stays for that OS. Module `windows.rs`
(Tauri windows) is easy to confuse with `cfg(windows)`, so rename it to `pages.rs` in X-W3 (S-M0 fixed only
nest-ui's module list; nest-app's is free).

### 2.6 Rayfish install per OS (one elevation prompt, pinned hashes)

Same rules as macOS (`nest-ui/src/install.rs` header): fixed script text compiled in; only the numeric uid or a
validated SID, plus a fixed mode word, cross into the elevated process; download as root/admin into a
root/admin-only temp dir, verify the pinned SHA-256 on that copy, install, then set the operator explicitly.

- Linux (`pkexec`; modes `install|update|grant|start`): asset `ray-linux-<arch>` or `-musl` (same rule as
  `rf:install.sh:74-80`: `ldd --version` says musl or glibc < 2.35) → `mktemp -d` (root 0700) → `sha256sum` vs pin →
  `/usr/local/bin` only if root-owned and not group/other-writable along the chain (else fallback
  `/opt/nestwork/bin/ray`, root 0755) → `install -o root -g root -m 0755` → `<ray> install` (writes the unit for the
  init found, restarts; `rf:src/cli/service.rs:220-240`) → `<ray> set-operator <uid>`. No init system: `ray install`
  fails and Rayfish's message is shown. `start`: `systemctl start rayfish` / `rc-service rayfish start` /
  `/etc/init.d/rayfish start` (the unit file is checked first). WSL without systemd: Rayfish's error.
- Windows x64 (UAC; modes `install|update|grant|start`): the elevated fixed script creates
  `%ProgramData%\Nestwork\setup\<random>` with a protected DACL (SYSTEM + Administrators only, `icacls
  /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F`). It does not use `%TEMP%`: for an admin
  user, that user's unelevated processes can write there (TOCTOU between hash check and msiexec). Then: download
  `ray-windows-x86_64.msi` → `Get-FileHash` vs pin → `msiexec /i <msi> /qn /norestart /l*v <log>` (0/3010 ok) →
  `& "$env:ProgramFiles\Rayfish\ray.exe" set-operator <account>`, where account = the passed SID translated with
  `[Security.Principal.SecurityIdentifier]::new($sid).Translate([Security.Principal.NTAccount])` (SID validated
  `^S-1-5-21-\d+-\d+-\d+-\d+$` before and inside the script; the elevated user may be a different admin). `grant`:
  set-operator only. `start`: `Start-Service rayfish`. Update: same MSI path (MSI upgrades in place). Exit codes map
  to typed errors (a cancelled UAC makes `Start-Process` throw "The operation was canceled by the user" → exit 1223).
  The prompt shows "Windows PowerShell" (Microsoft, verified), not "Nestwork" (like osascript, R5).
- Already installed: tables per OS mirror plan-menubar §1.1. Same version → no prompt; older → "Update"; newer →
  warn, never downgrade; installed but not running → "Start"; mutation "not authorized" → "Grant access". Windows
  also: service exists but `ray.exe` is missing or in another dir → "Repair (reinstall Rayfish)".
- Pins: `nest-ui/src/install.rs` grows to 8 hashes (2 macOS, 4 Linux, 1 Windows MSI; the arm64 exe only if Q9 says
  yes). One constant table `RAYFISH_ASSETS: &[(os, arch, libc, name, sha256)]`. `install.sh`/`install.ps1` get the
  same values from that table at render time (the release job reads them with a small `cargo run -p nest-ui
  --example pins` or a test that prints them): one source of truth. The release `verify` job compares them with the
  sidecars.

### 2.7 CI

| Workflow | Trigger | Jobs |
|---|---|---|
| `linux.yml` (exists) → rename `ci.yml` | push main, PR, manual | `linux` (as now), `macos` (`macos-15`: `scripts/check.sh`), `windows` (`windows-2022`, `shell: bash`: `scripts/check.sh`) |
| `release.yml` | tag `v*`, manual dry run | 2.1 |

`check.sh` stays the one gate; on Windows it runs the same four steps (Git Bash). `NW_REQUIRE_FISH` only on Linux.
Tests that need `/bin/sh`, Unix sockets or `fish`/`tcsh` are `cfg(unix)`; Windows-specific tests are
`cfg(windows)` and run only in the windows job. `unsafe-guard.sh` is unchanged unless Q3 = A (then the exception
becomes a list of two files and its self-test covers both). Caches: `Swatinem/rust-cache` (SHA-pinned), keyed per
OS, for CI only. The user's Mac runs nothing heavy: macOS proof moves to the `macos` job, and local `check.sh` stays
available. Once public, branch protection on `main` requires the three jobs (user setting).

### 2.8 Signing, Gatekeeper, SmartScreen (no purchase assumed)
- macOS: `curl` and `tar` set no `com.apple.quarantine`, so a script install runs ad-hoc-signed binaries without a
  Gatekeeper prompt (arm64 requires a valid ad-hoc signature: `bundle-app.sh` already signs; the CLI is
  linker-signed by default). A browser download of the tarball is quarantined and Gatekeeper refuses it (macOS 15+:
  System Settings → Privacy & Security → Open Anyway; docs/app-install.md §6 already says so). The engine
  LaunchAgent execs inside the bundle, which is fine once the bundle is not quarantined. Developer ID +
  notarization = Apple Developer Program, $99/yr (Q10).
- Windows: `Invoke-WebRequest -OutFile` does not add the Mark-of-the-Web (Zone.Identifier ADS), so script installs
  run without SmartScreen. A browser-downloaded unsigned zip/exe/MSI gets MotW, and SmartScreen shows "Windows
  protected your PC" (More info → Run anyway); unsigned binaries also earn no reputation. Cheapest mitigations
  (Q11): (1) script install as the documented path (free); (2) SignPath Foundation free OSS code signing (needs a
  public repo, an OSI license and CI-built artifacts; application + review, weeks); (3) Azure Trusted Signing (now
  "Artifact Signing"), Basic ≈ $9.99/month, eligibility limited by country/entity type (individual devs: US/Canada
  only at last check; verify for the user's country); (4) OV certificate ≈ $200-400/yr + mandatory HSM/token (a
  cloud HSM adds cost). EV no longer bypasses SmartScreen reputation (Microsoft change 2024), so it is not worth the
  premium. Signed or not, `ray`'s MSI is Rayfish's (unsigned today); the UAC prompt shows "Windows PowerShell"
  because we elevate PowerShell, not the MSI.
- Linux: no OS gate; attestations and `SHA256SUMS` provide integrity.

## 3. Alternatives rejected

| Alternative | Why not |
|---|---|
| AF_UNIX sockets on Windows (Win10 1803+) | std/tokio have no Windows AF_UNIX; `uds_windows` 1.2.1 is sync-only (async-io, not tokio); peer pid/SID needs `WSAIoctl` (unsafe); Rayfish itself uses a pipe. |
| tokio `named_pipe` alone | DACL only through `unsafe fn create_with_security_attributes_raw`; no server/client pid accessors for squat detection. The default DACL (Everyone read) is not an explicit boundary. |
| Loopback TCP for the control socket on Windows | Any local user can connect. We would need a token file anyway and would lose the OS-enforced boundary the pipe DACL gives. (Used for nest-link only, where Rayfish leaves no other way.) |
| `windows-acl` / `windows-permissions` crates for ACLs | Unmaintained since 2021; same risk as our own FFI, with less review. |
| Parsing `icacls` output to verify ACLs | Localized, unstable text; slow per open. (Used only to set a DACL inside the elevated setup script, by SID.) |
| Windows engine as a service (LocalSystem or per-user service) | Outside the user's desktop session, so no clipboard; install needs admin; identity.key would sit with SYSTEM. |
| Task Scheduler `ONLOGON` task for the engine | Creating one needs admin on default policy; the Run key is enough and per-user. |
| MSI / NSIS installer for Nestwork on Windows in v1 | WiX/NSIS toolchain, per-machine vs per-user decisions, and an unsigned MSI still meets SmartScreen. The zip + `install.ps1` is per-user, with no admin. Revisit with signing (Q11). |
| AppImage for the Linux app | Must bundle WebKitGTK (large, known breakage outside Ubuntu) and needs FUSE; the tray still depends on the desktop's SNI host. |
| Flatpak / Snap | The sandbox blocks pkexec of a root script, the Rayfish socket in `/var/run`, and autostart without portals; big packaging effort. |
| `.deb`/`.rpm` as the primary Linux path | Needs sudo for every install/upgrade and repo hosting for updates; keep as an optional artifact later (Q7). |
| Install scripts fetching "latest" and `SHA256SUMS` at run time | Two downloads from the same origin are no stronger than baked hashes, and the URL would not pin the version. |
| Bundling Rayfish binaries in our release/archives | Redistribution (MPL-2.0 binary + Wintun license), +35-40 MB per archive, and we would have to track Rayfish security releases; the pinned-hash download gives the same trust. |
| Calling Rayfish's own `install.sh` / `install.ps1` from our installers | They trust the same-origin sidecar, accept `RAY_SKIP_VERIFY` (`rf:install.ps1:11,80-102`), and fetch `latest` unless told otherwise. |
| `ray up` instead of `ray install` + `set-operator` (Linux/Windows) | `ray up` only installs when no daemon answers (`rf:src/cli/service.rs:149-180`); the operator would go to `$SUDO_USER` (unset under pkexec) or to the elevated account on Windows (wrong user for standard users). |
| Elevating with `ShellExecuteExW("runas")` | FFI (unsafe); PowerShell `Start-Process -Verb RunAs` does the same with no FFI. |
| Cross-compiling Windows from Linux (cargo-xwin) | MSVC SDK licensing/download fragility, Tauri resource compiler; the native `windows-2022` runner is free once public. |
| Universal (lipo) macOS binary | Doubles download size for everyone; install.sh picks the arch anyway. |
| Release cache restore | Cache poisoning surface across refs; a clean build per tag is ~5-10 min slower, acceptable. |

## 4. Slices

Tier: High = Cargo pins, CI/release permissions, scripts that run on users' machines or elevated, control/,
link/, identity.rs/private_fs, ray/, term.rs, clip/concealed.rs, install.rs, privileged.rs, commands/.
Size: S ≈ ½ day worker, M ≈ 1 day, L ≈ 2+ days (incl. review rounds). Every slice: `scripts/check.sh` green in CI on
every OS that exists at that point (linux, macos; windows from X-W0 on). Workers do not build for Linux/Windows
locally (heavy-builds rule) and push nothing. The orchestrator pushes a branch ref for CI only if the user allows CI
on branches (Q13); otherwise proof waits for the merge to `main`.

### Phase A: first release (macOS app + CLI, Linux CLI/engine)

**X0: public-repo prep + scope docs (Low, S). Needs nothing.**
Do: `LICENSE-MIT`, `LICENSE-APACHE`; `CHANGELOG.md` (Unreleased); README "Install" section (placeholder URLs
until X3); scrub real data in docs (1.5 list → placeholders like `<mac mesh IPv6>`, `<endpoint id>`,
`<WINDOWS_USER>`); AGENTS.md lines of §6; `docs/headless-core-plan.md` §11.5 gets "superseded by NW-31 (user,
2026-12-07): Windows in scope"; REVIEW.md: workflows/ and install scripts become High paths.
Done when: check.sh green; `git grep` for the 1.5 values finds nothing; AGENTS.md diff = §6.
Must work: no code change; history untouched (Q12 decides).

**X-R: Rayfish asset table for every OS (High: pins, S). Needs nothing (parallel with X0, X1).**
Do: in `nest-ui/src/install.rs` replace the two consts with `RAYFISH_ASSETS` (os, arch, libc, file name,
sha256), including the 6 hashes of 1.1 (+ arm64 exe only if Q9 = yes); macOS code reads the table (no behavior
change); `examples/rayfish_pins.rs` prints the table as `name sha256` lines (for the release job and install script
rendering).
Done when: existing macOS install tests unchanged and green; table test: names match `rf:src/update.rs:37-62`
naming, hashes are 64 lowercase hex, one entry per (os, arch, libc), `RAYFISH_VERSION` == ray-proto tag in root
Cargo.toml (the test reads the file).
Must work: a wrong-length or uppercase hash fails a test; no network in tests.

**X1: CI matrix (Medium, S). Needs nothing.**
Do: `linux.yml` → `ci.yml` with jobs `linux` (unchanged) and `macos` (`macos-15`, check.sh, `Swatinem/rust-cache`
SHA-pinned); triggers push main + pull_request + manual; all actions SHA-pinned; `permissions: contents: read`.
The Windows job comes in X-W0.
Done when: both jobs green on a branch push (or on main after merge); total time recorded.
Must work: fork PRs get no secrets (none exist); concurrency cancels superseded runs; the macOS job needs no GUI
(`nest-app` tests are already headless).

**X2: release workflow + release script (High: workflow permissions, supply chain; M). Needs X-R, X1.**
Do: `scripts/release.sh`, `.github/workflows/release.yml` (2.1: verify → build matrix → publish draft),
`bundle-app.sh --target/--out`, musl Linux CLI build (`rustup target add`, `musl-tools` apt), archives,
`SHA256SUMS`, attestations, `cargo about` notices, release notes from CHANGELOG. Linux archives hold the CLI only
until X-L1.
Done when: a `workflow_dispatch` dry run on a test tag (`v0.0.0-rc.1` on a branch, publish skipped) produces all
archives; each archive's `nestwork --version` prints the version (each job runs its own binary; macOS x86_64 checked
with `lipo -info`/`file` only); `release.sh` unit-tested in a temp git repo (bash test script, no network).
Must work: tag ≠ workspace version → verify fails before any build; tag not on main → fails; CHANGELOG section
missing → fails; pinned Rayfish hash ≠ sidecar → fails; a failing build job → no draft release; the publish job is
the only one with write permissions; re-running a tag replaces the draft, never a published release; archive layout
test (`tar -tzf` listing) stable.

**X3: `install.sh` (macOS + Linux) (High: runs on users' machines, optional sudo; M). Needs X2 (render step), X-R.**
Do: `scripts/install.sh.in` + render step in release.yml (version, base URL constant, archive hashes, Rayfish
table for `--with-rayfish`); behaviors of 2.2; `docs/install.md` (install, pin, upgrade, uninstall, verify with
`gh attestation verify`, Gatekeeper note for browser downloads).
Done when: `scripts/install-test.sh` (run in the CI linux + macos jobs, not in check.sh if it needs >30 s) renders
the template with a `file://` base URL pointing at fixture archives built in the test and runs install / reinstall /
upgrade / downgrade / uninstall into a temp `HOME`. The production render accepts only the constant
`https://github.com/amjadbouhouch/nestwork/releases/download/` prefix; the test render is a separate function in
the same script. shellcheck clean; `sh -n` under dash and bash.
Must work: unknown OS/arch → refuse, nothing written; hash mismatch → nothing installed, temp removed; truncated
script (cut at random byte) → runs nothing (main-at-end test); no `curl` → `wget` path; existing same version →
exit 0, no changes; running engine on macOS → booted out and restarted; `/Applications` not writable →
`~/Applications`; `--uninstall` keeps `~/.nestwork`; `--purge` asks for confirmation unless `--yes`;
`--with-rayfish` is the only path that calls `sudo`, and calls it once with the fixed script; PATH not modified
without `--modify-path`; paths with spaces in `HOME`.

Release point: cut v0.1.0 (user runs `scripts/release.sh 0.1.0`, orchestrator pushes, user publishes the draft).
Linux users get CLI + engine (`nestwork daemon` / `install.sh --service`); Rayfish on Linux via `--with-rayfish`.

### Phase B: Windows engine + CLI

**X-W0: nest-core/nest-cli compile and test on Windows (High: identity.rs/private_fs; L). Needs X1.**
Do: `ci.yml` job `windows` (`windows-2022`, `shell: bash`, check.sh); cfg-gate every Unix item of 1.2; `rustix`
under `[target.'cfg(unix)'.dependencies]`; `private_fs` Windows variant (2.3: reparse-point refusal, `same-file`
identity, home-inside-profile rule per Q3); Unix-only tests `cfg(unix)`; Windows twins for private_fs tests
(symlink + junction refusal, swapped file, home outside profile refused). Control/link/ray transports may be
`cfg(unix)`-only stubs returning `NestError::Unsupported("…on Windows yet")` (exit 2) until W1-W3.
Done when: windows job green; Linux/macOS unchanged; `nestwork --help` works on Windows; `nestwork status` says
"not yet on Windows" (exit 2) until X-W2.
Must work: symlinked `identity.key` → refused; junction for `.nestwork` → refused; `NEST_HOME=C:\elsewhere` →
refused with the reason (option C); file replaced between `symlink_metadata` and open → "changed" error; no
`unsafe` anywhere (guard unchanged unless Q3 = A, in which case this slice adds `identity/winacl.rs` + a guard
update).

**X-W1: control boundary on Windows: named pipe (High: control/; M). Needs X-W0.**
Do: 2.3 pipe server/client with `interprocess` 2.4.11 (`tokio` feature), `run/control.pipe` file, transport enum,
SID lookup, Engine::start binds the pipe on Windows; `nestwork daemon` works on Windows.
Done when: Windows CI tests: engine start → CLI `nestwork engine`/`pending` round trip; second engine →
`EngineAlreadyRunning`; caps/timeouts tests from `control/server.rs` run on the pipe.
Must work: pipe name taken by another process before start → engine fails with a clear error (first-instance flag)
and the client never talks to it (pid mismatch); stale `control.pipe` after a killed engine → "engine not running";
33rd connection refused like today; slow client → read timeout; DACL string asserted (deserialize → serialize
round trip equals expected SDDL); remote-clients-rejected flag set.

**X-W2: Rayfish client on Windows (High: ray/; M). Needs X-W0 (parallel with X-W1).**
Do: `RayClient`/`RayAdmin` on Windows connect with `tokio::time::timeout(ray_proto::ipc::connect())`; tests use a
fake pipe (`nest-testkit::fake_ray` Windows transport) under the existing `test-boundary` feature (a production
build cannot select a pipe name); Windows permission hint ("ask an administrator: `ray set-operator <you>`" in an
elevated terminal, text per `rf:src/daemon/ipc_dispatch.rs:95-96`).
Done when: all transport-independent `ray_*` tests run on Windows against fake_ray.
Must work: pipe missing → "Rayfish is not running" (exit 3); pipe busy > 5 s → ray-proto's error passed on; owner
not LocalSystem → refused (unit test of the mapping only; the real owner check lives in ray-proto); mutation refused
for a non-operator → Windows hint; `Join` 30 s timeout preserved.

**X-W4: CLI terminal, signals, clipboard on Windows (High: term.rs, cmd/shell.rs, clip/concealed.rs; M). Needs X-W0.**
Do: `encode_key` (crossterm KeyEvent → xterm bytes, pure, tested on all OSes); Windows input/resize path in
shell; `tokio::signal::windows` in daemon/session/forward/headless; `WSAEAFNOSUPPORT`; Windows concealed detection
(clipboard-win safe fns) + invite-code copy with `exclude_from_history/cloud`; hint wording per OS.
Done when: golden tests of `encode_key` (arrows, Home/End, F1-F12, Ctrl-letters, Alt-prefix, UTF-8 chars, paste);
the Windows CI test of concealed detection uses `#[ignore = "real clipboard"]`; manual: the user runs
`nestwork shell` from Windows Terminal and conhost to a Mac peer (vim arrows, resize, `~.`).
Must work: Ctrl-C in raw mode sent as 0x03 (not a local signal); `~.` disconnects; window resize propagates within
1 s; non-BMP characters; console without VT output (old conhost) → still works (crossterm handles output).

**X-W3: nest-link to/from Windows engines (High: link/; M-L). Needs X-W1.**
Do: the Windows engine serves nest-link on `127.0.0.1:<random>` + `run/link.port {port, token}`; the client chooses
`direct-tcpip` + token when the remote home is Windows-shaped, `direct-streamlocal` otherwise; token frame before
the handshake (constant-time compare, 32 bytes, max 1 frame, 5 s timeout); testkit ssh_server serves both channel
types (cite Rayfish Windows `direct-tcpip` behavior `rf:src/ssh_windows.rs:573-610`: rejects >253-byte host and
NUL, connect timeout).
Done when: a two_engines test with one engine in "Windows link mode" (selectable in tests on any OS via
`test-boundary`) does clip push/pull + services + approve flow; real Windows CI runs the same with the native
transport.
Must work: wrong/missing token → closed before handshake, nothing recorded as pending; port file unreadable →
"peer's engine not reachable" hint; stale port file (engine restarted) → new token read on retry; Unix peers
unchanged on the wire (old engines still interoperate); token never logged.

**X-P: `exec` to PowerShell peers (High: term.rs quoting; S-M). Needs nothing (any time).**
Do: 2.4 detection by remote home shape (cached per endpoint id), PowerShell quoting, refusal of `"`/empty args for
Windows targets, docs; manual check 9 in docs/windows-peer-test.md flips to "expected: machine name".
Done when: quoting golden tests incl. `'`, `$`, backtick, `;`, `|`, unicode; a fake Windows-shaped SFTP home in
testkit selects PowerShell quoting.
Must work: peer type unknown (SFTP fails) → POSIX quoting as today + note; `exit 7` → 7.

**X-W5: `install.ps1` + Windows release artifacts (High: script on users' machines; M). Needs X-W1..X-W4, X2.**
Do: `scripts/install.ps1.in`, release job `windows-x64` artifact (CLI only until X-WA1), 2.2 behaviors,
`-WithRayfish` (elevated fixed script of 2.6; needs an elevated shell, else exits with the instruction).
Done when: a Pester-free PowerShell test script in the windows CI job renders with a `file:` base and runs
install/upgrade/uninstall into a temp `LOCALAPPDATA`/`USERPROFILE`; PSScriptAnalyzer clean; runs under
`powershell.exe` 5.1 and `pwsh` 7.
Must work: hash mismatch → nothing installed; running elevated → refuses the per-user install with a hint; user PATH
entry added once (idempotent), removed on uninstall; running engine → renamed and replaced; ARM64 → x64 with a note.

Release point: v0.2.0 (Windows CLI + engine; Mac/Linux unchanged). Windows peers with the Nestwork engine get
clipboard/services/approvals with Mac/Linux.

### Phase C: Windows app

**X-WA1: nest-app on Windows: tray, autostart, engine hosting (High: Cargo/tauri.conf/build.rs; L). Needs X-W5.**
Do: Tauri deps for `any(macos, windows)`; `icons/icon.ico`; `#![cfg_attr(windows, windows_subsystem =
"windows")]`; `--engine`/`--autostart`; engine supervision with backoff; `nest-ui::agents` Windows = Run key
text/args (pure) + `nest-app` writer (`windows-registry` or `reg.exe`, Q-dep); rename `windows.rs` → `pages.rs`;
logs dir; release archive adds `nestwork-app.exe`; install.ps1 adds shortcut + Run key.
Done when: windows CI builds nest-app with Tauri and passes its tests (no display needed); the unsafe_code lint
passes (R1 re-proved on Windows); user screenshot of the tray menu on Windows 11 (+ Windows 10 if available).
Must work: second launch exits 0; engine killed → restarted ≤ 60 s; Run key points at a moved exe → repaired on
start; WebView2 missing → tray works, windows show a "WebView2 runtime needed" tray item; app quit leaves the engine
running (plan-menubar Q8); CSP/capabilities identical to macOS.

**X-WA2: Windows Rayfish setup + elevated installer (High: install.rs, privileged.rs; L). Needs X-WA1 (nest-ui part can start after X-R).**
Do: `nest-ui::setup` Windows facts + table; `nest-ui::install` Windows fixed PS script + `-EncodedCommand`
builder + exit-code map; `nest-app::privileged` Windows spawn (absolute powershell path, deadline, output cap);
Setup window texts per OS.
Done when: table tests for every "already installed" row (2.6); script text tests (no user text inside except the
validated SID/mode; base64 round trip); PowerShell script run in Windows CI with fakes (msiexec/ray stand-ins on a
test-only prefix, as the macOS `/bin/sh` tests do); the user runs the real UAC flow on a clean Windows account,
once as an admin user and once as a standard user with admin credentials (the operator must be the standard user).
Must work: UAC cancel → "Nothing was changed"; offline → DownloadFailed, setup dir removed; hash mismatch →
msiexec never runs; MSI 3010 → success + "restart recommended"; Rayfish already running same version → no prompt;
newer → warn; service exists but stopped → "Start" (one prompt); operator ends up = calling user's SID (checked by
a Status-free mutation retry); SID failing validation → refused before the prompt; double click → one prompt.

**X-WA3: Windows manual checks + docs (Low, S). Needs X-WA2.**
Do: `docs/manual-tests.md` Windows section; `docs/app-install.md` Windows; SmartScreen note.

Release point: v0.3.0 (Windows app).

### Phase D: Linux app

**X-LA1: nest-app on Linux: tray, autostart (High: Cargo/build.rs; L). Needs X-WA1 (same files).**
Do: Tauri deps for Linux (feature choice libappindicator vs ksni → Q6), CI image deps, XDG autostart (pure text in
nest-ui::agents + writer), `--autostart`, no-tray fallback window, release archive adds app + `.desktop` + icons,
install.sh installs them and checks runtime libs.
Done when: linux CI builds and tests nest-app with Tauri; user screenshots on Ubuntu 24.04 GNOME (+ one of
KDE/Fedora if available).
Must work: no tray host → `.desktop` launcher opens the devices window; Wayland session; `DISPLAY` missing (SSH
session) → app exits 2 with a message, engine still usable via CLI.

**X-LA2: Linux Rayfish setup + pkexec installer (High: install.rs, privileged.rs; M-L). Needs X-LA1 (nest-ui part after X-R).**
Do: Linux facts/table (systemd/OpenRC/SysV unit, binary chain ownership, socket, musl choice), fixed `sh` script,
`pkexec` spawn, no-agent fallback text with the exact `sudo` command (uid + mode only).
Done when: `/bin/sh` script tests with fakes (like macOS) incl. the musl/glibc choice; the user runs the real flow
on Ubuntu (systemd) and optionally Alpine (OpenRC).
Must work: pkexec dismissed (exit 126) → "Nothing was changed"; no pkexec → fallback text; `/usr/local/bin`
user-writable → `/opt/nestwork/bin`; WSL without systemd → Rayfish's error shown; operator = calling uid.

**X-LA3: Linux manual checks + docs (Low, S). Needs X-LA2.**

Release point: v0.4.0 (Linux app). Same product on all three OSes.

### Order (max 3 workers)
```
Wave 1: X0, X-R, X1
Wave 2: X2, X-W0, X-P            (X2 needs X-R+X1; X-W0 needs X1)
Wave 3: X3, X-W1, X-W2           → release v0.1.0 after X3
Wave 4: X-W4, X-W3, X-WA2(nest-ui part)
Wave 5: X-W5                      → release v0.2.0
Wave 6: X-WA1, X-LA2(nest-ui part)
Wave 7: X-WA2(nest-app part), X-LA1
Wave 8: X-WA3, X-LA2(nest-app part) → v0.3.0 after X-WA3
Wave 9: X-LA3                     → v0.4.0
```
Conflicts: X-W1, X-W2 and X-W3 each touch `nest-testkit` (separate files: `fake_ray.rs`, `two_engines.rs`,
`ssh_server.rs`) and `engine.rs` start-up (W1 binds the pipe, W3 the link listener), so W3 comes after W1. X-WA1 and
X-LA1 both edit `nest-app/Cargo.toml`, `build.rs` and `main.rs`, so they run in sequence. X3 and X-W5 both edit
`release.yml` (different jobs).

| Slice | Tier | Size |
|---|---|---|
| X0 | Low | S |
| X-R | High | S |
| X1 | Medium | S |
| X2 | High | M |
| X3 | High | M |
| X-W0 | High | L |
| X-W1 | High | M |
| X-W2 | High | M |
| X-W4 | High | M |
| X-W3 | High | M-L |
| X-P | High | S-M |
| X-W5 | High | M |
| X-WA1 | High | L |
| X-WA2 | High | L |
| X-WA3 | Low | S |
| X-LA1 | High | L |
| X-LA2 | High | M-L |
| X-LA3 | Low | S |

Total ≈ 18 slices, ~25-30 worker-days incl. review; first release after waves 1-3.

## 5. New dependencies (the orchestrator puts this list to the user; AGENTS.md: ask before a crate not in the plan)

| Crate | Version | Where | Why | Alternatives |
|---|---|---|---|---|
| `interprocess` | `=2.4.11`, `default-features = false`, `features = ["tokio"]` | `[target.'cfg(windows)']` of nest-core, nest-testkit | Windows control pipe with an SDDL DACL + first-instance flag + client/server pid, all safe API (1.3). 0BSD/Apache-2.0, MSRV 1.75; its windows-sys 0.61 is already locked (ray-proto). | tokio named_pipe + own unsafe (rule change); AF_UNIX (no tokio support). |
| `widestring` | `1.2.1` (already transitive via interprocess) | same, Windows only | `U16CString` for `SecurityDescriptor::deserialize(&U16CStr)`; interprocess does not re-export it | Encode by hand to `Vec<u16>` + `U16CStr::from_slice`, which still needs the type. |
| `same-file` | `1.0.6` (already in Cargo.lock via walkdir) | nest-core, Windows only | File identity (volume serial + file index) for the swap check that `(dev, ino)` does on Unix | std `windows_by_handle` (unstable). |
| `windows-registry` | `0.6.1` (already in the Windows tree via iroh-dns → ipconfig) | nest-app, Windows only (X-WA1) | HKCU Run key read/write, safe API | `reg.exe` subprocess (no dep; parse `reg query` output). |
| `crossterm` | existing `0.29`, add feature `event-stream` | nest-cli (Windows path of `shell`) | Async key/resize events on Windows | Blocking `event::read` in `spawn_blocking`. |
| Tauri Linux backend | no new crate; `tauri` 2.12.7 → tray-icon 0.25.1 backend feature (`libappindicator` default vs `ksni`) | nest-app, Linux (X-LA1) | Tray on Linux | Q6. |

No other crates, no npm, no Tauri plugins. No new `unsafe` (if Q3 = C).

Tools (not crate deps; pinned in workflows): `cargo-about` 0.9.3 (`cargo install --locked --version 0.9.3`),
`shellcheck` (apt), `PSScriptAnalyzer` (PowerShell Gallery, pinned version), `musl-tools` (apt).
GitHub Actions (SHA-pinned): `actions/checkout`, `actions/upload-artifact`, `actions/download-artifact`,
`actions/attest-build-provenance`, `Swatinem/rust-cache` (CI only). Releases are created with the preinstalled `gh`
CLI (no third-party release action).

If Q3 = A (ACL-strength checks on Windows): `windows-sys` `0.61.2` (already locked via ray-proto/interprocess)
with features `Win32_Security`, `Win32_Security_Authorization`, `Win32_Foundation`, `Win32_Storage_FileSystem`,
`Win32_System_Threading` as a direct Windows-only dep of nest-core, used only in the new exception file.

## 6. AGENTS.md lines that change (X0 writes the scope lines; each later slice adds its own)

- Line 2: "UI: macOS menu bar app …" → "UI: tray/menu bar app on macOS, Windows and Linux (`crates/nest-app`, Tauri
  v2); logic in `crates/nest-ui`." (X-WA1/X-LA1 flip each OS from "stub" to "app".)
- Line 5: "Targets: macOS and Linux; Windows is out of scope, but code must compile on Linux (cfg-gate macOS-only
  parts)." → "Targets: macOS (arm64, x86_64), Linux (x86_64, aarch64), Windows (x86_64). Code must build and pass
  check.sh on all three (CI jobs `linux`, `macos`, `windows`); cfg-gate OS-only parts; never leave an OS
  uncompilable."
- Build & test: add "CI runs check.sh on Linux, macOS and Windows (`.github/workflows/ci.yml`); do not build for
  other OSes locally." and "Releases: `scripts/release.sh X.Y.Z`, tag `vX.Y.Z`, `.github/workflows/release.yml`
  makes a draft release; install scripts are rendered from `scripts/install.{sh,ps1}.in`."
- Tests: "Tests needing a real clipboard/terminal are #[ignore]…" unchanged; add "OS-specific tests are
  `cfg(unix)`/`cfg(windows)`; a Unix-only test needs a Windows twin when the code path exists on Windows."
- Layout, nest-app: "Every Tauri dep under `cfg(target_os = "macos")`; other OSes build a stub (exit 2)." → "Tauri
  deps under `cfg(any(macos, windows[, linux]))`; an OS without its app slice builds the stub." `--engine` text:
  "runs the engine (LaunchAgent on macOS, Run key/tray-supervised on Windows, XDG autostart on Linux)".
- Rules, control boundary (new): "Windows control socket = named pipe with a per-user DACL, name + engine pid in
  `run/control.pipe`; the client checks the server pid. Windows nest-link = loopback TCP + token in
  `run/link.port`."
- Rules: "Never call ray_proto::ipc::connect/set_socket_path." → "Never call `ray_proto::ipc::set_socket_path`; never
  call `ray_proto::ipc::connect` on Unix. On Windows, production Rayfish connections use `ipc::connect()` inside a
  timeout (it checks the LocalSystem pipe owner); tests use the `test-boundary` fake pipe."
- Rules, secret files: "created 0600 in a 0700 dir; refuse symlinks" → "+ on Windows: home must be inside
  `%USERPROFILE%`, refuse reparse points (symlinks, junctions); ACLs inherited from the profile" (or, if Q3 = A,
  "explicit protected DACL, checked on open").
- Rules, unsafe: unchanged if Q3 = C. If Q3 = A: "…only `crates/nest-core/src/clip/concealed.rs` and
  `crates/nest-core/src/identity/winacl.rs` may `#![allow(unsafe_code)]`".
- Rules, root: "Root runs only the fixed script in nest-ui/src/install.rs via nest-app/src/privileged.rs" → "Root /
  elevated Administrator runs only the fixed per-OS scripts in nest-ui/src/install*.rs via nest-app/src/privileged.rs
  (osascript / pkexec / PowerShell `-Verb RunAs`); nothing user-controlled reaches them except the numeric uid or a
  validated SID and a fixed mode word."
- Rules, pins: "Pinned Rayfish binary hashes (nest-ui/src/install.rs)" → "`RAYFISH_ASSETS` in nest-ui/src/install.rs
  (every OS/arch/libc); the release workflow checks them against Rayfish's sidecars; install scripts get them at
  render time."
- Exit codes: add "Windows: `exec`/`shell` keep 255; signal exits (128+n) use the remote's numbering."
- Security-critical paths: add `.github/workflows/**`, `scripts/release.sh`, `scripts/install.sh.in`,
  `scripts/install.ps1.in`, `nest-core/src/control/` Windows transport (already in control/), `nest-core/src/link/`
  token code (already in link/), `nest-app/src/agents.rs` (Run key / autostart).
- Remote line: "Only the orchestrator pushes, and only `main` after a proven merge" → add "and release tags made by
  `scripts/release.sh`".

## 7. Testability

CI proves, per OS (check.sh in `ci.yml`):

| | Linux (container bookworm) | macOS (`macos-15`) | Windows (`windows-2022`) |
|---|---|---|---|
| fmt, clippy -D warnings, unsafe guard | ✓ | ✓ | ✓ |
| nest-core unit + integration (fake_ray, test SSH server, two engines) | ✓ Unix socket transports | ✓ | ✓ pipe / loopback-TCP transports (X-W1..W3) |
| private_fs: symlink/junction/swap refusal | ✓ | ✓ | ✓ (runner is admin → symlinks allowed) |
| control boundary | uid check | uid check | DACL string, first-instance, pid check, caps |
| nest-ui (views, setup tables, script text) | ✓ all OS tables | ✓ | ✓ |
| privileged scripts run with fakes | Linux `sh` script | macOS `sh` script | PowerShell script (5.1 + 7) |
| nest-app with Tauri | after X-LA1 | ✓ | after X-WA1 |
| install.sh / install.ps1 (`file:` base, temp HOME) | ✓ | ✓ | install.ps1 ✓ |
| release dry run (`workflow_dispatch`) | archives for all targets, `--version` per native target, SHA256SUMS, attestation step | | |

What CI cannot prove: that another user on the same machine is refused (runners have a single user; covered by
DACL/mode assertions, not live), real Rayfish behaviour (no daemon in tests by rule), UAC/pkexec/osascript prompts,
real tray rendering, WebView2-missing systems, GNOME without the AppIndicator extension, Gatekeeper/SmartScreen.

Only a person can check these (each phase's last slice lists them in docs/manual-tests.md):
- macOS: `curl | sh` on a clean user → app opens without a Gatekeeper prompt; browser download → Gatekeeper path.
- Windows 11 (and 10 if possible): `irm | iex` as a standard user; tray menu; Setup → UAC → Rayfish installed and
  operator = that user (try both an admin user and a standard user typing an admin's password); engine survives
  logoff/logon; `nestwork shell` from Windows Terminal to a Mac (keys, resize, `~.`); clipboard push/pull between
  Windows and Mac engines (X-W3); browser-downloaded zip → SmartScreen behaviour noted.
- Linux: Ubuntu 24.04 GNOME (tray shows), Fedora GNOME (no tray → fallback window), KDE; pkexec prompt; headless
  server with `install.sh --cli-only --with-rayfish --service`.
- Two-user test on one Windows box and one Linux box: the second user's `nestwork status` cannot reach the first
  user's engine (pipe open denied / socket EACCES).

The user owns the only Mac. For Windows/Linux machines (win1/win2 exist per docs/windows-peer-test.md; a Linux
desktop VM is needed), see Q14.

## 8. Risks

| Risk | Effect | Mitigation |
|---|---|---|
| R1 Windows engine boundary weaker than Unix without ACL checks (Q3 = C) | A user who loosened their own profile ACL, or `NEST_HOME` tricks, could expose `identity.key` | Home-inside-profile rule + reparse refusal; Q3 = A (unsafe module) if the user wants parity; document. |
| R2 nest-link to Windows needs a new transport (no `direct-streamlocal` in Rayfish Windows SSH) | Clipboard/services/approvals with Windows engines slip if X-W3 is hard | Token-gated loopback TCP keeps the same "only that login user" property; Unix peers untouched; X-W3 scoped alone. If it slips, v0.2.0 ships Windows CLI + engine with "link: Unix peers only". |
| R3 Windows `shell` key handling | Wrong arrows/F-keys, bad UX | Pure `encode_key` with golden tests; manual check in two terminals; `shell` on Windows can ship marked "preview". |
| R4 Tauri macros vs `unsafe_code = "deny"` on Windows/Linux | Build fails | Re-prove first thing in X-WA1/X-LA1 (R1 of plan-menubar was proven on macOS only); stop and ask if it fails. |
| R5 WebView2 absent / GNOME without tray | App looks broken | Tray-only degraded mode (Windows), `.desktop` window fallback (Linux), install scripts warn. |
| R6 Wrong operator on Windows (standard user + admin credentials) | Connected toggle fails after a "successful" setup | Explicit SID → `set-operator`; manual test with a standard user. |
| R7 Supply chain of the release pipeline (actions, tag pushes) | Malicious binaries signed by our checksums | SHA-pinned actions, least-privilege permissions, draft-then-publish by the user, attestations, branch/tag protection (user setting), no cache in release builds. |
| R8 Same-origin checksums | A compromised GitHub account defeats them | Documented; attestations; signing later (Q10/Q11). |
| R9 Rayfish drift: Windows/Linux daemons auto-update (`NodeStatus.auto_update`) or Rayfish changes asset names | Version check fails, setup downloads 404 | Pins per release; the release `verify` job checks pins against sidecars; same "newer than supported" warning as macOS. |
| R10 musl CLI and arboard (X11/Wayland via pure-Rust crates) | Clipboard fails on some desktops | arboard with `default-features = false` uses x11rb (pure Rust); Wayland data-control not enabled today (same behaviour as the current Linux build); note in docs. |
| R11 CI time/flakiness on Windows (slow builds, timing tests) | Slow worker loops | rust-cache, timing margins (REVIEW.md); the Windows job may start non-blocking for 1 week, then become required. |
| R12 macOS Intel coverage | x86_64 macOS build untested | `file`/`lipo` checks only; optional `macos-15-intel` job (Q8). Intel runner availability is time-limited (GitHub's last Intel image; recheck). |
| R13 Downgrades rewrite state files without newer fields | Lost settings after a downgrade | Warn in install scripts; the `#[serde(default)]` rule is already in place. |
| R14 Public repo exposes history (author email, real mesh IPv6/endpoint id in old commits) | Privacy | Q12; low technical risk (mesh IPv6 not routable outside the network). |
| R15 Antivirus heuristics flag an unsigned new Rust exe on Windows | Quarantine on download | Script install, later signing; submit false positives to Microsoft if seen. |

## 9. Open questions for the user

1. Release cadence and first version: first public release `v0.1.0` (macOS app + CLI, Linux CLI/engine) as soon as
   X0-X3 land, then v0.2.0 Windows CLI, v0.3.0 Windows app, v0.4.0 Linux app? Recommend: yes.
2. Draft or auto-publish: should the release workflow make a draft you publish with one click, or publish directly?
   Recommend: draft.
3. Windows secret-file boundary: (C) no new unsafe; the home must be inside `%USERPROFILE%`, rely on the profile's
   ACL, refuse reparse points. Or (A) allow a second unsafe exception file (`nest-core/src/identity/winacl.rs`,
   ~200 lines, windows-sys) that sets a protected DACL and checks owner/ACEs on every open, like the 0600 checks?
   Recommend: C for v0.2.0, A as a later hardening slice if you want parity.
4. Windows control transport dep: is `interprocess` 2.4.11 (Windows only) OK? Recommend: yes.
5. Install locations: per-user by default (macOS `/Applications` if writable else `~/Applications`, CLI in
   `~/.local/bin`; Linux `~/.local`; Windows `%LOCALAPPDATA%\Programs\Nestwork`), no sudo/admin except for Rayfish?
   Recommend: yes.
6. Linux tray backend and no-tray desktops: AppIndicator (GTK, Tauri default) or KSNI (D-Bus, no GTK for the
   tray)? And on GNOME without the extension: a fallback window, or tell users to install the extension? Recommend:
   Tauri's default (AppIndicator) + fallback window + a docs line about the extension.
7. Linux packages: tarball via install.sh only, or also a `.deb` (sudo install, apt deps resolved)? Recommend:
   tarball only for v0.4.0; `.deb` later on request.
8. macOS Intel: build only (cross-compiled, untested), or also run tests on `macos-15-intel`? Recommend: build
   only; add the Intel job if you or a user has an Intel Mac.
9. Windows ARM64: skip in v1 (the x64 build runs under emulation; Rayfish arm64 has no MSI), or add native arm64
   Nestwork + the bare-exe/Wintun Rayfish path? Recommend: skip in v1.
10. Apple Developer ID ($99/yr) + notarization before announcing the project publicly? Needed only for browser
    downloads; `curl | sh` works without it. Recommend: not yet; decide when someone outside your machines asks.
11. Windows signing: apply to SignPath Foundation (free for OSS, review takes weeks) now that the repo goes public;
    Azure Trusted/Artifact Signing ≈ $9.99/month if your country/entity is eligible; OV cert ≈ $200-400/yr + HSM.
    Recommend: apply to SignPath after v0.2.0; script install meanwhile.
12. Going public, history: scrub the real mesh IPv6, endpoint id and Windows account name from HEAD docs (X0), and
    (a) keep history as is, or (b) squash/rewrite history before making the repo public (this changes every commit
    id; the old author email stays in any commit you keep; use a GitHub `noreply` email for future commits if you
    prefer). Recommend: scrub HEAD + keep history (low risk), and switch to the noreply email from now on.
13. CI on worker branches: may the orchestrator push worker branches (not main) so Windows/Linux CI proves a slice
    before merge? Today only `main` is pushed. Recommend: yes for `X-W*`/`X-WA*`/`X-LA*` (no Windows machine
    locally); otherwise proof happens after merge and fixes come as follow-up commits.
14. Test machines: can win1/win2 run the Nestwork engine + app tests (they were Rayfish-only peers), and is a Linux
    desktop (a VM is fine) available for X-LA3? Needed for the manual checks of §7.
15. Exec to PowerShell peers (X-P): fix now (independent, small) or after the Windows release? Recommend: now; it is
    cheap and the gap is visible in docs.

## 10. Decisions
(empty: orchestrator + user fill this)
- 2026-12-07 user: repo is public; commits use the owner's personal email (repo-local git config). History rewritten
  (mailmap + scrub of real IPv6 / endpoint id / Windows account / local path) and force-pushed.
  X0 no longer scrubs (done); X0 keeps LICENSE/CHANGELOG/README/AGENTS/§11.5/REVIEW.md.
- Q13 (user): yes; the orchestrator pushes worker branches (never main) for CI and deletes them after merge.
- Q14 (user): the user has an agent on the Windows machine and will install Nestwork there for manual checks.
- The user delegated all other technical choices to the orchestrator ("do whatever it takes", "I trust you").
  Orchestrator decisions:
  Q1 yes (v0.1.0 → v0.4.0 by phase). Q2 draft releases. Q3 = C in X-W0, plus new slice X-W6 (High, M):
  A (`identity/winacl.rs`, 2nd unsafe exception, protected DACL set + checked on open), landing before v0.2.0.
  Q4 approve interprocess =2.4.11, widestring, same-file, windows-registry (Windows-only). Q5 per-user installs.
  Q6 AppIndicator + fallback window. Q7 tarball only. Q8 build-only Intel mac. Q9 skip Windows arm64 in v1.
  Q10 no Apple ID yet. Q11 SignPath application after v0.2.0 (user action, later). Q15 X-P in wave 2.
  §6 rule change accepted: Windows uses ray_proto::ipc::connect() inside a timeout.
