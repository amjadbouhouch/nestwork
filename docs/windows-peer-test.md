# Mac ↔ Windows peer test

> Past record (run 2026-12-07). The Windows peers ran only Rayfish because `nestwork` had no Windows build then. Since v0.2.0 the Nestwork engine and CLI run on Windows too (tray app since v0.2.3), so a Windows peer can now run the engine itself.

A real-machine test of `nestwork` on the Mac against Windows peers that run only Rayfish. An agent on each Windows machine follows [windows-peer-setup.md](windows-peer-setup.md), or [windows-peer-setup-no-admin.md](windows-peer-setup-no-admin.md) without admin. Names: network `home`, Mac `mac`, Windows machines `win1`, `win2`.

If the no-admin setup ends on Path B (WSL), the peer is Linux: login user `hello`, check 8 uses `win1:/home`, and check 9 must print the machine name (bash, no PowerShell gap).

This proves Rayfish control from `nestwork`, the mesh SSH shell, SFTP browsing, port forward and port sharing against real Rayfish v0.5.21. It cannot test clipboard, `services` or `pending/approve`, which need the `nestwork` engine on the peer.

## A. Mac setup (once)

1. Rayfish CLI daemon, pinned:
   ```sh
   curl -fsSL https://rayfish.xyz/install.sh | RAY_VERSION=v0.5.21 sh
   sudo ray up
   sudo ray set-operator "$USER"
   ray --version          # 0.5.21
   ```
2. `nestwork` on PATH: `cargo install --path crates/nest-cli --locked` (into `~/.cargo/bin`), then `nestwork --version`.
3. Network, with this Mac as coordinator:
   ```sh
   ray create --name home --hostname mac
   nestwork status        # row for `home`, role coordinator
   ```
4. Give the Windows agents [windows-peer-setup.md](windows-peer-setup.md). When each is ready, give it its own single-use invite:
   ```sh
   nestwork invite create home --hostname win1 --expires 30m
   nestwork invite create home --hostname win2 --expires 30m
   ```
5. Login user per Windows machine (`WINDOWS_USER` from each agent's report):
   ```sh
   mkdir -m 700 -p ~/.nestwork
   cat >> ~/.nestwork/config.toml <<'EOF'
   [ssh.users]
   win1 = "<WINDOWS_USER of win1>"
   win2 = "<WINDOWS_USER of win2>"
   EOF
   ```

## B. Checks (run for win1, then win2)

Write anything that differs in section C, with the exact output.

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
| 9 | `nestwork exec win1 -- hostname` | the machine name (nestwork sees the `/C:/…` SFTP home and quotes for PowerShell), no note on stderr. Then run section B2. |
| 10 | `nestwork ssh-access status` | Mac's own mesh SSH state (Windows grants live on Windows: `ray ssh show` there) |
| 11 | `python3 -m http.server 8765 --bind ::` (2nd terminal), then `nestwork share 8765 --network home --peer win1` | share confirmed. On win1: `curl.exe -6 http://mac.home.ray:8765/` returns a directory listing |
| 12 | `nestwork unshare 8765 --network home` | `Done.`; on win1 the same `curl.exe` now fails |
| 13 | Optional, if win1 has a service on 127.0.0.1 (`netstat -ano \| findstr 127.0.0.1 \| findstr LISTENING` there): `nestwork forward win1:<port>` | `127.0.0.1:<port>` on the Mac reaches it |
| 14 | On win1: `ray ssh deny home mac`; then on Mac `nestwork shell win1` | refused, hint mentions mesh SSH access; exit 255 |
| 15 | On win1: `ray ssh allow home mac -u <WINDOWS_USER>` again; `nestwork shell win1` | works again |

## B2. `exec` on a native Windows peer (Path A only)

Background: [exec-windows.md](exec-windows.md). Skip on Path B, where WSL is Linux and uses bash quoting like any Unix peer. Type the commands in zsh or bash on the Mac.

First, on win1 (PowerShell, as WINDOWS_USER), make an argument printer:
```powershell
Set-Content -Path "$HOME\argv.ps1" -Value '$args | ForEach-Object { "[$_]" }'
```

| # | Do (on the Mac) | Expect |
|---|---|---|
| 9.1 | `nestwork exec win1 -- cmd /c exit 7; echo $?` | `7` |
| 9.2 | `nestwork exec win1 -- powershell -NoProfile -Command 'exit 5'; echo $?` | `5` |
| 9.3 | `nestwork exec win1 -- Get-Item 'C:\no\such'; echo $?` | PowerShell error text, `1` |
| 9.4 | `nestwork exec win1 -- nosuchcommand; echo $?` | "not recognized" error, `1` |
| 9.5 | `nestwork exec win1 -- Write-Output 'a b' '$env:USERNAME' '$(hostname)' 'a;b\|c&d' '(1){2}@3#4' "it's" 'x’y' '-Recurse' '`n' '日本 🦀'` | each argument on its own line, exactly as typed (no user name, no host name, `` `n `` stays two characters) |
| 9.6 | `nestwork exec win1 -- powershell -NoProfile -ExecutionPolicy Bypass -File argv.ps1 'a b' '$x' 'C:\My Files' 'x;y' '日本'` | `[a b]` `[$x]` `[C:\My Files]` `[x;y]` `[日本]` (one per line: a program got the same arguments) |
| 9.7 | `nestwork exec win1 -- Write-Output 'say "hi"'; echo $?` | `nestwork: word 2 of the command contains a double quote …`, `255`, nothing run |
| 9.8 | `nestwork exec win1 -- Write-Output ''; echo $?` | `nestwork: word 2 of the command is empty …`, `255` |
| 9.9 | `nestwork exec win1 -- powershell -NoProfile -Command 'Get-ChildItem \| Select-Object -First 3'` | three entries of the home folder |
| 9.10 | `code='Write-Output "q""q"'; nestwork exec win1 -- powershell -NoProfile -EncodedCommand "$(printf %s "$code" \| iconv -t UTF-16LE \| base64 \| tr -d '\n')"` | `q"q` |
| 9.11 | `printf 'a\nb\n' \| nestwork exec win1 -- findstr b` | `b` (stdin reaches the program) |

In the tables, `\|` is a plain `|` (escaped for Markdown). Write any output that differs in section C (rows 9.1 to 9.11).

## C. Results

Run 2026-12-07, win1 = WSL2 Ubuntu (Path B, kernel 5.15.167.4-microsoft-standard-WSL2), Mac on Rayfish 0.5.21 CLI daemon.

| # | win1 | win2 | Notes / exact output when different |
|---|---|---|---|
| 1 | pass | | PEERS 1, ONLINE 1 |
| 2 | pass | | `online direct 179.2ms` (Rayfish showed packet loss) |
| 3 | pass | | 3/3, rtt 70-356 ms |
| 4-5 | pass | | interactive shell checked by user |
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
