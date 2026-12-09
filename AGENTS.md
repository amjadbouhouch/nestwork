# Nestwork
Private mesh network app. This repo: headless engine (Rust) + `nestwork` CLI.
UI: tray/menu bar app on macOS, Windows and Linux (`crates/nest-app`, Tauri v2); logic in `crates/nest-ui`. Today only macOS has the app; Windows and Linux build a stub until their app slices land. On macOS the engine runs as a LaunchAgent; the app is a control-socket client (docs/headless-core-plan.md §2).
Network base: Rayfish (pinned git tag in Cargo.toml). Never modify Rayfish; talk to it via ray-proto only.
Plan: docs/headless-core-plan.md (§11 decisions are binding). Targets: macOS (arm64, x86_64), Linux (x86_64, aarch64), Windows (x86_64). Code must build and pass check.sh on all three (CI jobs `linux`, `macos`, `windows`; the `windows` job arrives with X-W0); cfg-gate OS-only parts; never leave an OS uncompilable.

## Build & test
scripts/check.sh   # unsafe guard; release-script tests (scripts/release-test.sh); cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace
Aliases: `cargo t` (test --workspace), `cargo lint` (clippy -D warnings). Cold build ~1-3 min (iroh via ray-proto), +~1-2 min on macOS for Tauri (first build only).
`cargo run -p nest-app` needs a GUI session (menu bar icon); tests never do.
scripts/bundle-app.sh [--target <triple>] [--out <dir>]   # macOS: release build → <target>/bundle/Nestwork.app, ad-hoc signed; installs nothing (docs/app-install.md)
CI runs check.sh on Linux, macOS and Windows (`.github/workflows/ci.yml`; until X1 it is `linux.yml`, Linux only; the windows job arrives with X-W0); do not build for other OSes locally.
Releases: `scripts/release.sh X.Y.Z` on a clean `main` (bumps the workspace version and CHANGELOG, commits, annotated tag `vX.Y.Z`; never pushes); pushing the tag runs `.github/workflows/release.yml` (verify → build → draft release; `workflow_dispatch` = dry run, never publishes). Its checks live in `scripts/release-steps.sh`, archives in `scripts/package-release.sh`, notices in `about.toml`. `install.sh` is rendered from `scripts/install.sh.in` (`release-steps.sh render-install`, in `assemble`; tests: `scripts/install-test.sh`, ~1 min, a ci.yml step, not in check.sh); `install.ps1` is rendered from `scripts/install.ps1.in` (`release-steps.sh render-install-ps1`, with the elevated Rayfish script `WINDOWS_SCRIPT` = nest-ui/src/install/rayfish_windows.ps1; tests: `scripts/install-test.ps1`, ~3 min per shell, windows CI job under powershell.exe 5.1 and pwsh 7; lint: `scripts/ps-lint.ps1`, PSScriptAnalyzer pinned by hash).
Tests must not need: a Rayfish daemon, a second machine, sudo, network, or the real clipboard. Use nest-testkit.
Tests needing a real clipboard/terminal are #[ignore] with a reason string.
OS-specific tests are `cfg(unix)`/`cfg(windows)`; a Unix-only test needs a Windows twin when the code path exists on Windows.
Never change env vars in-process (`set_var` is unsafe in edition 2024): set them on a child process.

## Layout
- crates/nest-core: the engine. One module per area; `lib.rs` declares them all.
- crates/nest-cli: binary `nestwork`. `main.rs` holds the subcommand enum; each subcommand lives in `src/cmd/<name>.rs` with its own `Args` (clap) and `async fn run(args) -> anyhow::Result<ExitCode>`.
- crates/nest-testkit: test-only helpers: fake_ray.rs, ssh_server.rs, homes.rs (TempHome), two_engines.rs.
- crates/nest-ui: menu bar app logic, pure Rust, no Tauri; built and tested on macOS and Linux (view, setup, install, agents, qr).
- crates/nest-app: binary `nestwork-app` (`Nestwork` in the .app bundle; never name a bin `Nestwork`: on case-insensitive APFS it overwrites `nestwork`), Tauri glue only. Every Tauri dep under `cfg(target_os = "macos")`; other OSes build a stub (exit 2). `src/main.rs`: `--engine` runs the engine as the LaunchAgent (S-M4); else the tray app (one instance: `Paths::app_lock`). Commands in `src/commands/<window>.rs`; pages in `ui/`.
- Home dir: `~/.nestwork`, or `$NEST_HOME` (absolute). All paths come from `nest_core::Paths`; never build them by hand.
- Exit codes: 0 ok, 1 error, 2 usage or not yet implemented, 3 Rayfish daemon or engine not running. Mapping in `cmd/mod.rs`. Exception: `exec` and `shell` exit 255 for every failure after argument parsing (like OpenSSH; usage stays 2), so a remote `exit 1` stays distinguishable; remote exit status and 128+n for signals pass through. Windows: `exec`/`shell` keep 255; signal exits (128+n) use the remote's (Linux) numbering, and console events stand for signals (Ctrl-C INT, Ctrl-Break QUIT, window closed HUP; logoff/shutdown map to TERM but are not delivered to a process that loads user32; `cmd/session.rs`).

## Rules
- Async = tokio. No blocking calls on runtime threads (use spawn_blocking for arboard/listeners).
- unsafe_code is denied everywhere; only crates/nest-core/src/clip/concealed.rs, crates/nest-core/src/identity/winacl.rs and crates/nest-app/src/menu_switch.rs may `#![allow(unsafe_code)]` (scripts/unsafe-guard.sh enforces; every member Cargo.toml keeps `[lints] workspace = true`). winacl.rs holds Windows calls only; every ACL decision is safe code in identity/acl.rs, tested on all OSes. menu_switch.rs (macOS) holds AppKit calls only for the menu's switch row; its texts and states come from safe code in nest-ui view.rs, tested on all OSes.
- One ray-proto connection per request; always with a timeout. Never call `ray_proto::ipc::set_socket_path`; never call `ray_proto::ipc::connect` on Unix. On Windows, production Rayfish connections use `ipc::connect()` inside the request's one timeout (it checks the pipe was created by LocalSystem); tests use the `test-boundary` fake pipe. `test-boundary` never reaches a release build: build shipped binaries by package (`-p nest-cli`, `-p nest-app`); an optimized build with it does not compile.
- Dial peers by PeerStatus.ipv6, never DNS names.
- Never log invite codes, keys, clipboard text, or file contents. Log sizes and ids only.
- Files with secrets (identity.key, approvals.toml, known_peers.toml) are created 0600 in a 0700 dir; refuse symlinks. Windows: an explicit protected DACL (owner = the user; only the user and SYSTEM) set at creation and checked on the open handle; home inside `%USERPROFILE%`; refuse reparse points (symlinks, junctions).
- Every socket/frame reader has a max frame size and a read timeout.
- Windows control socket = named pipe (`control/transport/pipe.rs`): random name per engine start, first-instance flag, DACL for the current user and SYSTEM only, remote clients rejected; name + engine pid + 32-byte proof (OS RNG, per start) in `run/control.pipe`; the engine sends the proof first on every connection (busy too); the client opens the pipe at identification level (`security_qos_flags`) and sends nothing until the server pid equals the record's and the first 32 bytes equal its proof (constant-time compare; never log the proof). Windows nest-link = loopback TCP + token in `run/link.port` (X-W3).
- New wire structs: msgpack named maps (rmp_serde::to_vec_named); add fields with #[serde(default)].
- lib.rs module list is fixed by S0; main.rs subcommand list is fixed by S0 except by an owner decision recorded in the CHANGELOG (`open`, `close`: L2); nest-ui `lib.rs` module list is fixed by S-M0; add files inside your module or cmd file only.
- UI logic goes in nest-ui with tests; nest-app holds only Tauri glue.
- Webview: local files only, CSP `default-src 'self'`, no npm, no remote URLs, no Tauri plugins; peer text via `textContent` only. A new command goes in `commands::handler`, `APP_COMMANDS` in build.rs, and only the capability of the window that needs it.
- Root runs only the fixed script in nest-ui/src/install.rs, via nest-app/src/privileged.rs or via `install.sh --with-rayfish` (one `sudo`; the release job renders the same text in, `examples/rayfish_root_script.rs`); nothing user-controlled reaches it except the numeric uid. Windows: an Administrator runs only the fixed `nest-ui/src/install/rayfish_windows.ps1` (`WINDOWS_SCRIPT`), via `install.ps1 -WithRayfish` (one UAC prompt; the release job renders the same text in); nothing user-controlled reaches it except a validated SID and one fixed mode word (`install`, `update`, `grant`, `start`); its third argument is L5's fixed `WINDOWS_RULE_SCRIPT`, rendered in like the script.
- An elevated Windows PowerShell runs only the fixed scripts `WINDOWS_RULE_SCRIPT` and `WINDOWS_RULE_REMOVE` in nest-core/src/services/host_fw.rs, pasted by the user from Nestwork's hint or via `install.ps1` (X-W5; `examples/windows_rule_script.rs`, `examples/windows_rule_remove.rs` print them); no variable part. No Nestwork binary runs elevated.
- Pinned Rayfish binary hashes (`RAYFISH_ASSETS` in nest-ui/src/install.rs, every OS/arch/libc; `cargo run -q -p nest-ui --example rayfish_pins` prints them) live next to the ray-proto tag pin in spirit: bump together.
- Errors: `nest_core::NestError` (thiserror) in the engine; `anyhow` only in nest-cli.
- Dependencies: versions are pinned once in root `[workspace.dependencies]`; members use `x.workspace = true`. Ask before adding a crate not in the plan.
- No startup work: no file writes or network calls before a command actually needs them (`--help` touches nothing).
- Test doubles (fake_ray, test SSH server) must be as strict as Rayfish for every field you use; cite the Rayfish source line.
- Never put peer-supplied text (hostnames, network names, claimed ids) inside a command hint the user may paste; use endpoint ids or fingerprints.
- See REVIEW.md "Checked every time" before you commit.
- Conventional commits. Remote: `origin` (public GitHub). Only the orchestrator pushes: `main` after a proven merge, worker branches for CI only (deleted after merge), and release tags made by `scripts/release.sh`.

## Security-critical paths (High review)
ray/mutate.rs, ssh/, term.rs, forward.rs, identity.rs, identity/acl.rs, identity/winacl.rs, approvals.rs, link/, control/, clip/concealed.rs, clip/sync.rs, nest-app/src/menu_switch.rs, nest-cli cmd/shell.rs, Cargo.toml pins, nest-ui/src/install.rs, nest-ui/src/install/rayfish_windows.ps1, nest-core/src/services/host_fw.rs, nest-core/examples/windows_rule_*.rs, nest-app/src/privileged.rs, nest-app/src/commands/, nest-app/tauri.conf.json, nest-app/capabilities/, nest-app/build.rs (APP_COMMANDS), .github/workflows/**, scripts/release.sh, scripts/release-steps.sh, scripts/package-release.sh, scripts/install.sh.in, scripts/install.ps1.in. See REVIEW.md.
