# Handoff: continuing Nestwork on a Windows machine (2026-12-08)

Work moves from the owner's Mac to a Windows machine. This file is everything the next session needs
that is not already in the code. Read it with `AGENTS.md`, `REVIEW.md` and `docs/xplat-plan.md`.

## 1. Where things stand

- **v0.1.0 is released** (published 2026-12-08, marked latest): macOS app + CLI (Apple silicon, Intel) and
  Linux CLI/engine (x86_64, aarch64), `install.sh`, `SHA256SUMS`, build attestations.
  Install: `curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh`.
  The owner confirmed it installs.
- **`main` = `412f9a1`** (`chore(release): v0.1.0`), CI green on Linux, macOS and Windows.
- **Windows today:** `nest-core` and `nest-cli` compile and pass `scripts/check.sh` on Windows (X-W0), but the
  engine's transports are placeholders: the control socket, the Rayfish client and nest-link return
  "not yet on Windows" (exit 2). There is **no Windows download yet**; that is v0.2.0.
  Talking *to* a Windows peer from Mac/Linux already works (`nestwork exec <win-peer> -- …`, X-P,
  `docs/exec-windows.md`).
- **The epic:** NW-31, cross-platform v1. Plan: `docs/xplat-plan.md` (a copy of the planner's file;
  §10 Decisions are binding and settle every §9 question). Releases by phase:
  v0.1.0 Mac + Linux CLI (done) → **v0.2.0 Windows engine + CLI** → v0.3.0 Windows app → v0.4.0 Linux app.

## 2. What to do next (in this order)

The tracker (apm, project NW) lives on the Mac. Its open items, so nothing is lost:

| Id | Slice | Status | Needs |
|---|---|---|---|
| NW-39 | **X-W1** Windows control boundary: named pipe (`interprocess` =2.4.11) | next | X-W0 (done) |
| NW-40 | **X-W2** Rayfish client on Windows (`ray_proto::ipc::connect()` inside a timeout) | next, parallel with X-W1 | X-W0 |
| NW-42 | X-W4 terminal, signals, clipboard on Windows | todo | X-W0 |
| NW-41 | X-W3 nest-link to/from Windows (loopback TCP + 32-byte token) | todo | X-W1 |
| NW-44 | X-W6 Windows ACL checks for secret files (`identity/winacl.rs`, 2nd `unsafe` exception) | todo, before v0.2.0 | X-W0 |
| NW-43 | X-W5 `install.ps1` + Windows release artifact → **release v0.2.0** | todo | X-W1..X-W4, X-W6 |
| NW-45..47 | X-WA1..3 Windows tray app, UAC Rayfish setup, manual checks → v0.3.0 | todo | X-W5 |
| NW-48..50 | X-LA1..3 Linux tray app, pkexec setup, manual checks → v0.4.0 | todo | X-WA1 |
| NW-15 | guided "re-create network" flow | low | — |
| NW-18 | macOS menu bar app v1: manual checks §19 still open | needs the Mac | — |

Each slice's "Do / Done when / Must work" is in `docs/xplat-plan.md` §4 (Phase B, C, D). Dependencies
approved for these slices: plan §5 and §10 Q4 (`interprocess` =2.4.11, `widestring`, `same-file`,
`windows-registry`, all Windows-only). Ask the owner before any other new crate.

Smaller open items:

1. **Faster macOS CI:** in `.github/workflows/ci.yml` job `macos`, `scripts/install-test.sh` takes 3-4 min
   (each test 3-9 s on macOS vs ~0 s on Linux). Run it at the same time as `scripts/check.sh` (e.g. in one
   step: start it in the background, run check.sh, `wait` and fail if either failed). Saves ~3-4 min per run.
2. **Linux `--with-rayfish`:** today it only *prints* the pinned install steps (no sudo on Linux by design).
   Recommended to the owner: install with one `sudo` like the macOS path, same fixed hash-checked script.
   The owner has not said no; fold into v0.2.0 unless they object.
3. **Manual Windows checks** of exec to a Windows peer: `docs/windows-peer-test.md` section B2,
   rows 9.1-9.11. Now possible on this machine.
4. Optional: wording "idle — not checked recently" for Rayfish peers that are idle (Rayfish only marks a peer
   offline after a failed reach within 300 s; `rf:src/daemon/mesh/diagnostics.rs:26, 648-660`).

## 3. Set up the Windows machine

1. Install Git for Windows (gives Git Bash), the Visual Studio Build Tools with the "Desktop development with
   C++" workload (MSVC linker + Windows SDK), rustup (MSVC host), and the GitHub CLI (`gh auth login`).
2. Clone: `git clone https://github.com/amjadbouhouch/nestwork`. `.gitattributes` forces LF on every file
   (the bash scripts and `include_str!` tests need it); do not override it. If paths get too long:
   `git config core.longpaths true`.
3. Commit identity (repo-local, not global): use the same personal address as the existing commits —
   `git config user.name "$(git log -1 --format=%an)"` and `git config user.email "$(git log -1 --format=%ae)"`.
   Never the work address.
4. Toolchain: `rust-toolchain.toml` pins 1.97.1; `rustup toolchain install` in the repo installs it.
5. Run the gate from **Git Bash**: `scripts/check.sh` (the same command CI's `windows` job runs).
   Symlink tests skip when the account may not create symlinks; turn on Windows **Developer Mode** (or set
   `NW_REQUIRE_SYMLINKS=1` to make a missing privilege a failure, as CI does).
6. Build only for Windows here. macOS and Linux are proved by CI (`.github/workflows/ci.yml`, jobs
   `linux`, `macos`, `windows`): push a branch and read the run.

## 4. Rules that are not obvious from the code

- **Public repo.** Never commit personal data: real mesh IPv6 addresses, endpoint ids, Windows account names,
  local paths (`C:\Users\<name>`, `/Users/<name>`), emails. Use placeholders.
- **Pushing:** `main` only after the change is proved green on all three OSes. The proven routine:
  merge locally → push the merge to a scratch branch (`merge-check`) → CI green on linux, macos, windows →
  `git push origin main` → delete the scratch branch. Feature branches may be pushed for CI; delete after merge.
- **Never run anything privileged for real** to "check" it: no elevated PowerShell, UAC prompts, `msiexec`,
  `sc.exe` changes, `ray install`/`set-operator`, sudo, osascript. Tests use fakes.
- **Never run the real installer against your own profile.** `install.sh`/`install.ps1` tests use temp homes.
- **Never log** invite codes, keys, clipboard text or file contents (sizes and ids only).
- **Rayfish:** never modify it; talk to it only via `ray-proto` (pinned tag v0.5.21). Every claim about its
  behavior cites `rf:file:line` in a clone of `https://github.com/rayfish/rayfish` at that tag.
  On Windows, Rayfish's SSH runs Windows PowerShell 5.1 via `-EncodedCommand`
  (`rf:src/ssh_windows/login.rs:693-704`, `process.rs:760-797`) and its SSH server has **no Unix-socket
  channels**, hence the nest-link plan on Windows: loopback TCP + token (X-W3).
- **Windows home boundary (decision Q3 = C):** the Nestwork home must be inside `%USERPROFILE%` (checked by
  file identity via `same-file`), reparse points (symlinks, junctions) are refused, no `unsafe` except the
  planned `identity/winacl.rs` (X-W6) next to `clip/concealed.rs`.

## 5. Lessons from the last session (save yourself the debugging)

- **Windows refuses a file for a moment while a rename replaces it** ("Access is denied", os error 5).
  `read_private_file` now retries that on Windows only (1..64 ms, 8 attempts; `identity.rs` `busy`). Any new
  code that opens a file other processes replace by rename needs the same treatment.
- **Engine lock and child processes:** a child process forked by a parallel test can hold a copy of
  `run/engine.lock` until it execs, so an immediate restart may see `EngineAlreadyRunning`. The testkit
  `restart` waits for the lock (`wait_for_lock_free`). Expect the same with the Windows pipe/lock in X-W1.
- **CI quirks:**
  - GitHub's macOS arm64 runners are sometimes out of capacity: a job waits 15 min, then is cancelled
    ("not acquired by Runner"). Rerun only the failed jobs: `gh run rerun <id> --failed`.
  - The Linux job runs in a container where pid 1 does not reap zombies (a killed test process stays `Z`).
  - CI uses **shellcheck 0.9**; it reports things newer versions do not (SC2015, SC2016, SC2209…).
  - Caches (`Swatinem/rust-cache`) are saved from `main` only; branch runs reuse them. ~2.3 GB used of the
    10 GB repo limit. With cache: Linux ~2.5 min, Windows ~3 min, macOS ~6-8 min of work.
  - When a push does not start a run (it happened during an Actions outage), dispatch it:
    `gh workflow run ci.yml --ref <branch>`, and always look runs up by commit
    (`gh api "repos/amjadbouhouch/nestwork/actions/workflows/ci.yml/runs?head_sha=<sha>"`).
- **Releases** (`AGENTS.md` "Releases"): `gh workflow run release.yml --ref main` is a dry run (never
  publishes); download its artifacts and check them. Then `scripts/release.sh X.Y.Z` on a clean `main`
  (only a newer version; the same version was allowed only for the first release), then
  `git push --atomic origin main vX.Y.Z`. The workflow waits for CI green on that commit, builds, and makes a
  **draft**; the owner publishes it. A draft's assets 404 on `releases/latest/...` until published.
  Check a release: `shasum -a 256 -c SHA256SUMS` and `gh attestation verify <file> --repo amjadbouhouch/nestwork`.
  v0.2.0 adds the Windows job and `install.ps1` (rendered from `scripts/install.ps1.in`, X-W5).

## 6. The owner

- Not a systems specialist: explain in plain words, no jargon; they delegated all technical choices
  ("do whatever it takes"). Stop only for product decisions or anything risky/irreversible.
- They watch disk space; keep build output in check.
- They test on their own machines (a Mac, Windows peers that run Rayfish) and report back with screenshots.
