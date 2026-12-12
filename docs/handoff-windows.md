# Handoff: continuing Nestwork on a Windows machine (2026-12-08)

> Past record of the state at v0.1.0. Since then Windows shipped: engine, CLI and `install.ps1` in v0.2.0, the tray app in v0.2.3, and every release since is a 0.2.x patch. Slices X-W1 to X-W6 in §2 have shipped; the Linux app (X-LA1) has not. The v0.3.0 and v0.4.0 phases did not happen as numbered.

Work moved from the owner's Mac to a Windows machine. Read this with `AGENTS.md`, `REVIEW.md` and `docs/xplat-plan.md`.

## 1. Where things stand

- v0.1.0, released 2026-12-08 and marked latest: macOS app and CLI (Apple silicon, Intel), Linux CLI and engine (x86_64, aarch64), `install.sh`, `SHA256SUMS`, build attestations. The owner confirmed `curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh` installs. `main` = `412f9a1`, CI green on Linux, macOS and Windows.
- Windows: `nest-core` and `nest-cli` passed `scripts/check.sh` (X-W0), but the control socket, the Rayfish client and nest-link returned "not yet on Windows" (exit 2), and there was no Windows download. `nestwork exec <win-peer> -- …` from Mac or Linux already worked (X-P, `docs/exec-windows.md`).
- Epic NW-31, cross-platform v1. Plan: `docs/xplat-plan.md` (§10 Decisions are binding and settle every §9 question). Planned: v0.2.0 Windows engine + CLI, v0.3.0 Windows app, v0.4.0 Linux app.

## 2. What to do next (in this order)

Open items in the tracker (apm, project NW, on the Mac):

| Id | Slice | Status | Needs |
|---|---|---|---|
| NW-39 | X-W1 Windows control boundary: named pipe (`interprocess` =2.4.11) | next | X-W0 (done) |
| NW-40 | X-W2 Rayfish client on Windows (`ray_proto::ipc::connect()` inside a timeout) | next, parallel with X-W1 | X-W0 |
| NW-42 | X-W4 terminal, signals, clipboard on Windows | todo | X-W0 |
| NW-41 | X-W3 nest-link to/from Windows (loopback TCP + 32-byte token) | todo | X-W1 |
| NW-44 | X-W6 Windows ACL checks for secret files (`identity/winacl.rs`, 2nd `unsafe` exception) | todo, before v0.2.0 | X-W0 |
| NW-43 | X-W5 `install.ps1` + Windows release artifact, then release v0.2.0 | todo | X-W1..X-W4, X-W6 |
| NW-45..47 | X-WA1..3 Windows tray app, UAC Rayfish setup, manual checks, then v0.3.0 | todo | X-W5 |
| NW-48..50 | X-LA1..3 Linux tray app, pkexec setup, manual checks, then v0.4.0 | todo | X-WA1 |
| NW-15 | guided "re-create network" flow | low | none |
| NW-18 | macOS menu bar app v1: manual checks §19 still open | needs the Mac | none |

Each slice's "Do / Done when / Must work" is in `docs/xplat-plan.md` §4. Approved Windows-only crates: `interprocess` =2.4.11, `widestring`, `same-file`, `windows-registry` (plan §5, §10 Q4). Ask the owner before any other.

Smaller items:

1. Faster macOS CI: `scripts/install-test.sh` takes 3-4 min in job `macos` (3-9 s per test, about 0 s on Linux). Run it in the background during `scripts/check.sh`, then `wait` and fail if either failed.
2. Linux `--with-rayfish` only printed the pinned steps. Recommended: one `sudo` with the same fixed hash-checked script, as on macOS. The owner had not objected; fold into v0.2.0.
3. Manual checks of exec to a Windows peer: `docs/windows-peer-test.md` section B2, rows 9.1-9.11.
4. Optional: "idle, not checked recently" for idle Rayfish peers. Rayfish marks a peer offline only after a failed reach within 300 s (`rf:src/daemon/mesh/diagnostics.rs:26, 648-660`).

## 3. Set up the Windows machine

1. Install Git for Windows (Git Bash), Visual Studio Build Tools with "Desktop development with C++" (MSVC linker, Windows SDK), rustup (MSVC host) and the GitHub CLI (`gh auth login`).
2. `git clone https://github.com/amjadbouhouch/nestwork`. `.gitattributes` forces LF on every file for the bash scripts and `include_str!` tests; do not override it. Long paths: `git config core.longpaths true`.
3. Repo-local commit identity, the same personal address as the existing commits, never the work address: `git config user.name "$(git log -1 --format=%an)"` and `git config user.email "$(git log -1 --format=%ae)"`.
4. `rustup toolchain install` in the repo installs the pinned 1.97.1 (`rust-toolchain.toml`).
5. Run `scripts/check.sh` from Git Bash, as CI's `windows` job does. Symlink tests skip when the account may not create symlinks: turn on Developer Mode, or set `NW_REQUIRE_SYMLINKS=1` to make that a failure, as CI does.
6. Build only for Windows. CI proves macOS and Linux (`.github/workflows/ci.yml`, jobs `linux`, `macos`, `windows`): push a branch and read the run.

## 4. Rules that are not obvious from the code

- Public repo: never commit real mesh IPv6 addresses, endpoint ids, Windows account names, local paths (`C:\Users\<name>`, `/Users/<name>`) or emails. Use placeholders.
- Push `main` only when green on all three OSes: merge locally, push the merge to a scratch branch (`merge-check`), wait for CI green on linux, macos and windows, `git push origin main`, delete the scratch branch. Feature branches may be pushed for CI and are deleted after merge.
- Never run anything privileged for real to check it: no elevated PowerShell, UAC prompts, `msiexec`, `sc.exe` changes, `ray install`/`set-operator`, sudo, osascript. Tests use fakes. Never run the real installer against your own profile; `install.sh` and `install.ps1` tests use temp homes.
- Never log invite codes, keys, clipboard text or file contents (sizes and ids only).
- Never modify Rayfish; use only `ray-proto` (tag v0.5.21). Cite `rf:file:line` from a clone of `https://github.com/rayfish/rayfish` at that tag for every claim about it. On Windows its SSH runs Windows PowerShell 5.1 via `-EncodedCommand` (`rf:src/ssh_windows/login.rs:693-704`, `process.rs:760-797`) and has no Unix-socket channels, hence nest-link over loopback TCP + token (X-W3).
- Windows home boundary (decision Q3 = C): the home must be inside `%USERPROFILE%` (checked by file identity via `same-file`), reparse points (symlinks, junctions) are refused, and no `unsafe` except the planned `identity/winacl.rs` (X-W6) next to `clip/concealed.rs`.

## 5. Lessons from the last session (save yourself the debugging)

- Windows refuses a file for a moment while a rename replaces it ("Access is denied", os error 5). `read_private_file` retries on Windows only (1..64 ms, 8 attempts; `identity.rs` `busy`). New code that opens a file others replace by rename needs the same.
- A child forked by a parallel test can hold a copy of `run/engine.lock` until it execs, so an immediate restart may see `EngineAlreadyRunning`. The testkit `restart` waits (`wait_for_lock_free`). Expect the same with the Windows pipe and lock (X-W1).
- CI quirks:
  - macOS arm64 runners sometimes have no capacity: the job waits 15 min and is cancelled ("not acquired by Runner"). `gh run rerun <id> --failed`.
  - The Linux job's container has a pid 1 that does not reap zombies (a killed test process stays `Z`).
  - shellcheck 0.9 reports things newer versions do not (SC2015, SC2016, SC2209…).
  - `Swatinem/rust-cache` saves from `main` only; branches reuse it. About 2.3 GB of the 10 GB limit used. With cache: Linux ~2.5 min, Windows ~3 min, macOS ~6-8 min.
  - If a push starts no run (seen during an Actions outage): `gh workflow run ci.yml --ref <branch>`. Always find runs by commit: `gh api "repos/amjadbouhouch/nestwork/actions/workflows/ci.yml/runs?head_sha=<sha>"`.
- Releases (`AGENTS.md` "Releases"): `gh workflow run release.yml --ref main` is a dry run; check its artifacts. Then `scripts/release.sh X.Y.Z` on a clean `main` (a newer version only; the same version was allowed only for the first release) and `git push --atomic origin main vX.Y.Z`. The workflow waits for CI green on that commit, builds, and makes a draft the owner publishes; until then `releases/latest/...` assets 404. Verify with `shasum -a 256 -c SHA256SUMS` and `gh attestation verify <file> --repo amjadbouhouch/nestwork`. v0.2.0 adds the Windows job and `install.ps1` (from `scripts/install.ps1.in`, X-W5).

## 6. The owner

- Not a systems specialist: plain words, no jargon. They delegated all technical choices ("do whatever it takes"). Stop only for product decisions or anything risky or irreversible.
- They watch disk space; keep build output in check.
- They test on their own machines (a Mac, Windows peers that run Rayfish) and report back with screenshots.
