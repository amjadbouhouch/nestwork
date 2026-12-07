# Mac ↔ Windows peer test

Real-machine test of `nestwork` on this Mac against Windows peers that run **only Rayfish**
(`nestwork` has no Windows build in v1). Windows side: [windows-peer-setup.md](windows-peer-setup.md),
run by an agent on each Windows machine. Names used here: network `home`, Mac `mac`,
Windows machines `win1`, `win2`.

No admin on Windows: the agent follows [windows-peer-setup-no-admin.md](windows-peer-setup-no-admin.md).
If it ends on **Path B (WSL)** the peer is Linux: login user `hello`, check 8 uses `win1:/home`,
and check 9 must print the machine name (bash, no PowerShell gap).

What this can prove: Rayfish control from `nestwork`, mesh SSH shell, SFTP browsing,
port forward and port sharing against real Rayfish v0.5.21.
What it cannot: clipboard, `services`, `pending/approve` (they need the `nestwork` engine on the peer).

## A. Mac setup (once)

1. Rayfish CLI daemon, pinned:
   ```sh
   curl -fsSL https://rayfish.xyz/install.sh | RAY_VERSION=v0.5.21 sh
   sudo ray up
   sudo ray set-operator "$USER"
   ray --version          # 0.5.21
   ```
2. `nestwork` on PATH: `cargo install --path crates/nest-cli --locked` (puts it in `~/.cargo/bin`),
   then `nestwork --version`.
3. Network (this Mac becomes its coordinator):
   ```sh
   ray create --name home --hostname mac
   nestwork status        # row for `home`, role coordinator
   ```
4. Hand the Windows agents [windows-peer-setup.md](windows-peer-setup.md). When each says it is ready,
   create its single-use invite and give it the code:
   ```sh
   nestwork invite create home --hostname win1 --expires 30m
   nestwork invite create home --hostname win2 --expires 30m
   ```
5. Login user per Windows machine (from each agent's report, `WINDOWS_USER`):
   ```sh
   mkdir -m 700 -p ~/.nestwork
   cat >> ~/.nestwork/config.toml <<'EOF'
   [ssh.users]
   win1 = "<WINDOWS_USER of win1>"
   win2 = "<WINDOWS_USER of win2>"
   EOF
   ```

## B. Checks (run for win1, then win2)

Tick each. Write what differs in section C, with the exact output.

| # | Do | Expect |
|---|---|---|
| 1 | `nestwork status` | `home` row; PEERS 2 |
| 2 | `nestwork peers` | `win1` row, STATE `online`, LINK `direct` or `relay`, an RTT |
| 3 | `nestwork ping win1` | answers with an RTT |
| 4 | `nestwork shell win1` | Windows PowerShell prompt as WINDOWS_USER; `whoami`, `dir` work; window resize OK; `~.` at line start disconnects |
| 5 | `nestwork shell win1` again | no host-key question/warning (key pinned on first use in step 4) |
| 6 | `nestwork ls win1:` | Windows home folder listing, includes `nestwork-test.txt` |
| 7 | `nestwork cat win1:nestwork-test.txt` | `hello from win1` |
| 8 | `nestwork ls win1:/C:/Users` | the Users folder (Windows SFTP path form) |
| 9 | `nestwork exec win1 -- hostname` | **Known gap, expected wrong:** prints the word `hostname` instead of the machine name. `exec` quotes for POSIX/fish/csh shells; Windows mesh SSH runs PowerShell, where `'hostname'` is a string. Record the output. |
| 10 | `nestwork ssh-access status` | Mac's own mesh SSH state (Windows grants live on Windows: `ray ssh show` there) |
| 11 | `python3 -m http.server 8765 --bind ::` (2nd terminal), then `nestwork share 8765 --network home --peer win1` | share confirmed. On win1: `curl.exe -6 http://mac.home.ray:8765/` returns a directory listing |
| 12 | `nestwork unshare 8765 --network home` | `Done.`; on win1 the same `curl.exe` now fails |
| 13 | Optional, if win1 has a service on 127.0.0.1 (`netstat -ano \| findstr 127.0.0.1 \| findstr LISTENING` there): `nestwork forward win1:<port>` | `127.0.0.1:<port>` on the Mac reaches it |
| 14 | On win1: `ray ssh deny home mac`; then on Mac `nestwork shell win1` | refused, hint mentions mesh SSH access; exit 255 |
| 15 | On win1: `ray ssh allow home mac -u <WINDOWS_USER>` again; `nestwork shell win1` | works again |

## C. Results

Run 2026-12-07, win1 = WSL2 Ubuntu (Path B, kernel 5.15.167.4-microsoft-standard-WSL2), Mac on Rayfish 0.5.21 CLI daemon.

| # | win1 | win2 | Notes / exact output when different |
|---|---|---|---|
| 1 | pass | | PEERS 1, ONLINE 1 |
| 2 | pass | | `online direct 179.2ms` (Rayfish showed packet loss) |
| 3 | pass | | 3/3, rtt 70–356 ms |
| 4–5 | pass | | interactive shell checked by user |
| 6 | pass | | first connection printed `new host key SHA256:… (pinned)` |
| 7 | pass | | `hello from win1` |
| 8 | pass | | `win1:/home` (WSL) |
| 9 | pass | | prints `<WINDOWS_USER>`; args `'a b'` and `'$HOME;*'` arrive literally; `exit 7` → 7; signal → 143 |
| 10 | pass | | Mac mesh SSH off, no grants (correct for this Mac) |
| 11 | pass | | before share: curl timeout; after: `shared-ok` |
| 12 | pass | | `Done. Nothing else lets TCP port 8765 in…`; curl timeout again |
| 13 | pass | | `forward win1:8799 --local 18799` → `forwarded-ok`; Ctrl-C exit 0 |
| 14 | pass | | `win1 (<WIN1_ID>) refused SSH login as <WINDOWS_USER>. On that machine, allow this one: `ray ssh allow <network> <this machine> --user <WINDOWS_USER>`` (placeholders only, no peer text) |
| 15 | | | re-allow pending |
| extra | pass | | `trust-reset win1` forgot the key; next `ls` re-pinned it; `ls win1:/no/such/dir` → `not found`, exit 1 |
