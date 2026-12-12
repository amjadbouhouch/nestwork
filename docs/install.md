# Install Nestwork

Every release has an `install.sh` (macOS, Linux; sections 1 to 8) and an `install.ps1` (Windows,
section 9). Each installs that release only, for your user, without sudo or administrator rights,
and checks every download against the SHA-256 built into it.

| OS | What | Where |
|---|---|---|
| macOS (Apple silicon, Intel) | `Nestwork.app` (menu bar app and engine) | `/Applications` if your account may write there, else `~/Applications` |
| macOS | `nestwork` command | `~/.local/bin/nestwork` |
| Linux (x86_64, aarch64) | `nestwork` command and engine (static, any distro) | `~/.local/bin/nestwork` |
| Windows (x64; ARM64 runs the x64 build) | `nestwork.exe` (command and engine) and `nestwork-app.exe` (tray app) | `%LOCALAPPDATA%\Programs\Nestwork\` |

`install.sh` needs `curl` (or `wget`), `tar` and `sha256sum` (or `shasum`). It never changes
`~/.nestwork` (engine key, approvals, known peers) unless you run `--uninstall --purge`.

What your machines can reach on each other: [lan-access.md](lan-access.md).

## 1. Install

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh
```

Options go after `sh -s --`:

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh -s -- --modify-path
```

| Option | Does |
|---|---|
| `--cli-only` | macOS: the `nestwork` command only, no app |
| `--modify-path` | adds `~/.local/bin` to `PATH` (one line in `~/.zprofile` or `~/.profile`); without it the script prints the line |
| `--with-rayfish` | also installs Rayfish (section 6) |
| `--no-start` | does not open the app or restart the engine |
| `--uninstall` | section 4 |
| `--purge` | with `--uninstall`: also deletes `~/.nestwork`; asks first unless `--yes` |
| `--help` | lists the options |

On macOS the script then opens Nestwork, and its Setup installs Rayfish and the engine
([app-install.md](app-install.md) §3). On Linux, run `nestwork daemon`, or the engine as a user
service (section 10). On an unsupported CPU or OS the script stops before writing anything.

## 2. Pin a version

The release URL is the pin:

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/download/v0.1.0/install.sh | sh
```

## 3. Upgrade and downgrade

Run the one-liner of the version you want. On macOS it quits the app, replaces it and starts the
engine from the new one. If your account cannot write the old copy in `/Applications`, the new one
goes to `~/Applications`; remove the old one with an admin account. On Linux a running engine
keeps the old code until it restarts; a `systemd --user` unit named `nestwork.service` is
restarted for you.

A downgrade works but warns: settings only the newer version knows are dropped.

## 4. Uninstall

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh -s -- --uninstall
```

It removes the app, its two LaunchAgents, `~/.local/bin/nestwork` and the `--modify-path` line.
`~/.nestwork` stays. To delete it too, add `--purge` (it asks first; `--yes` skips the question).
This machine then comes back as a new engine, and peers see a changed engine key. `--purge` also
deletes `~/Library/Logs/Nestwork`. With `NEST_HOME` set, that folder is not deleted.

Rayfish is never removed, because its state may hold a network key. `sudo ray uninstall` removes
its service ([app-install.md](app-install.md) §5).

Open networks stay open, because their rules belong to Rayfish. Run `nestwork close <network>` for
each open network first ([lan-access.md](lan-access.md) §7).

## 5. Verify before you run

`curl … | sh` runs the script as it arrives. To check it first:

```sh
curl -fsSLO https://github.com/amjadbouhouch/nestwork/releases/download/v0.1.0/install.sh
gh attestation verify install.sh --repo amjadbouhouch/nestwork
sh install.sh
```

The attestation proves this repository's release workflow built the file; it works on every
release file. `SHA256SUMS` lists every file: `shasum -a 256 -c SHA256SUMS --ignore-missing`
(`sha256sum` on Linux). The SHA-256 check alone catches a corrupt download, not a compromised
account. A download cut off midway runs nothing.

## 6. Rayfish (`--with-rayfish`)

Nestwork needs Rayfish (the version the release notes name) running as a system service.

- macOS: the app's Setup does it with one password dialog. `--with-rayfish` does the same from the
  terminal: `sudo` asks once, then runs the app's fixed script as root with an empty environment.
  It downloads the pinned Rayfish binary, checks its SHA-256, installs it into a root-owned
  directory and runs `ray install` and `ray set-operator <your uid>`. Only your numeric user id
  reaches it. It is skipped when `Rayfish.app` is installed, and refused when run as root.
- Linux: the script does not use sudo. It prints the steps for this machine, with the pinned
  SHA-256, for you to run:

  ```sh
  cd "$(mktemp -d)"
  curl -fLO --proto '=https' https://github.com/rayfish/rayfish/releases/download/v<version>/ray-linux-x86_64
  echo '<pinned sha256>  ray-linux-x86_64' | sha256sum -c -
  sudo install -o root -g root -m 0755 ray-linux-x86_64 /usr/local/bin/ray
  sudo /usr/local/bin/ray install
  sudo /usr/local/bin/ray set-operator <your uid>
  ```

## 7. macOS Gatekeeper

The app is signed ad hoc, not notarized. `install.sh` downloads with `curl`, which sets no
quarantine flag, so the app opens without a prompt. A tarball downloaded in a browser is
quarantined: move `Nestwork.app` to Applications first, then allow it once (System Settings →
Privacy & Security → Open Anyway). See [app-install.md](app-install.md) §6.

## 8. By hand

Each release has `nestwork-vX.Y.Z-<os>-<arch>.tar.gz` (`macos-arm64`, `macos-x86_64`,
`linux-x86_64`, `linux-aarch64`). Unpack it, put `bin/nestwork` on your `PATH`, and on macOS move
`Nestwork.app` to `/Applications`. On Windows, unpack `nestwork-vX.Y.Z-windows-x86_64.zip`
(`nestwork.exe`, `nestwork-app.exe` and the license files) and put its folder on your `PATH`.

## 9. Windows (`install.ps1`)

Windows 10 or 11 on x64 (ARM64 runs the x64 build by emulation), in Windows PowerShell 5.1 or
PowerShell 7. Use a normal PowerShell window: in one opened with "Run as administrator" the
installer stops and changes nothing. It never asks for administrator rights, except once with
`-WithRayfish`.

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1 | iex
```

One version only:

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/download/v0.2.0/install.ps1 | iex
```

It downloads the release zip, checks its SHA-256 (a mismatch installs nothing) and puts
`nestwork.exe`, `nestwork-app.exe` and the license files into `%LOCALAPPDATA%\Programs\Nestwork\`.
It adds that folder to your user `PATH`, adds a `Nestwork` Start menu shortcut, turns on Open at
login (first install only), and starts the tray app, which starts the engine. If the app fails to
start, it names `%LOCALAPPDATA%\Nestwork\Logs\app.log`. It never overwrites a shortcut or an Open
at login value that Nestwork did not make.

An upgrade stops your Nestwork programs that run from that folder, replaces the files and starts
the app again. A file that cannot be replaced is renamed `.old` and deleted on the next run. If the
old tray app keeps running, quit it (`Quit Nestwork` in its menu) and start Nestwork from the Start
menu. A downgrade works but warns.

Options are switches, or environment variables set before the one-liner (`iex` passes no
arguments). A variable must be `1` or unset; anything else stops the installer (exit 2):

| Switch | Variable | Does |
|---|---|---|
| `-WithRayfish` | `$env:NESTWORK_WITH_RAYFISH = '1'` | also installs Rayfish and the firewall rule (below) |
| `-NoAutostart` | `$env:NESTWORK_NO_AUTOSTART = '1'` | does not turn on Open at login |
| `-NoStart` | `$env:NESTWORK_NO_START = '1'` | does not start the app at the end |
| `-Uninstall` | `$env:NESTWORK_UNINSTALL = '1'` | removes Nestwork |
| `-Purge` | `$env:NESTWORK_PURGE = '1'` | with `-Uninstall`: also deletes `%USERPROFILE%\.nestwork`, after asking |
| `-Yes` | `$env:NESTWORK_YES = '1'` | with `-Purge`: deletes without asking |

```powershell
& ([scriptblock]::Create((irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1))) -WithRayfish
```

A variable stays set in that window; `Remove-Item Env:NESTWORK_UNINSTALL` clears it. The exit code
(0 done, 1 error, 2 usage) is in `$LASTEXITCODE`.

### Windows Firewall

Your machines reach this PC through one rule, `Nestwork-Mesh-In` (inbound, mesh addresses
`200::/7` only, no edge traversal). Without administrator rights the installer never changes the
firewall: it checks for the rule and, if it is missing, prints the fixed script to run once in
PowerShell opened as Administrator ([lan-access.md](lan-access.md#windows)). With `-WithRayfish`,
the administrator prompt adds the rule too. `nestwork status` and `nestwork open` print the same
script when the firewall may block your machines.

### Uninstall on Windows

`-Uninstall` stops Nestwork and removes `%LOCALAPPDATA%\Programs\Nestwork` and its `PATH` entry,
plus the shortcut and the Open at login value when they start this install's app. `%USERPROFILE%\.nestwork` (engine key, approvals) stays
unless you add `-Purge`, which asks first; where it cannot ask, it stops unless you add `-Yes`.
With `NEST_HOME` set, that folder is not deleted.

Rayfish stays; remove it with Settings > Apps > Installed apps > Rayfish > Uninstall. The
`Nestwork-Mesh-In` rule stays too, and the installer prints the line that removes it, to run in
PowerShell opened as Administrator.

### Rayfish on Windows (`-WithRayfish`)

x64 only. The installer first checks, without administrator rights, whether Rayfish is installed,
running, recent enough and controlled by your account. If all is fine there is no prompt. It never
downgrades a newer Rayfish.

Otherwise Windows asks once for administrator permission (the prompt names Windows PowerShell). The
elevated part is a fixed script built into `install.ps1`. It gets only your account's SID and one
fixed word for what to do, and runs no file of yours. To install or update Rayfish it:

1. Makes a folder under `%ProgramData%\Nestwork\setup` that only SYSTEM and Administrators can
   change. If that path exists as a link or belongs to someone else, it stops.
2. Downloads `ray-windows-x86_64.msi` and checks its pinned SHA-256 (a mismatch installs nothing).
3. Runs `msiexec /i … /qn /norestart`. If that fails, its log is kept at
   `%ProgramData%\Nestwork\setup\msiexec.log`.
4. Runs `ray set-operator <your account>`. Rayfish has one operator account, so this replaces any
   other account that controlled it.
5. Deletes the download folder.

Then it adds or updates the `Nestwork-Mesh-In` rule. If you answer No, Nestwork stays installed;
run the installer again with `-WithRayfish` to retry. An error names the step that failed.

What it cannot protect against: the elevated part ignores commands and modules placed in your own
folders, but a program that already runs as your account can wait for the prompt and reach the
elevated PowerShell in other ways (for example the `COR_PROFILER` environment variables). Windows
does not treat an administrator's "Yes" prompt as a security boundary. If you do not trust what
runs in your account, do not use `-WithRayfish`; install Rayfish yourself.

To do that, install `ray-windows-x86_64.msi` from Rayfish's release (the version the release notes
name). Then, in PowerShell opened as Administrator, run
`& "$env:ProgramFiles\Rayfish\ray.exe" set-operator <account>`, where `<account>` is what `whoami`
prints in your normal window.

### Verify on Windows

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/download/v0.2.0/install.ps1 -OutFile install.ps1
gh attestation verify install.ps1 --repo amjadbouhouch/nestwork
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

`-ExecutionPolicy Bypass` applies to that one `powershell` process only.

## 10. Linux: the engine as a user service

The engine uses the clipboard through X11 (XWayland on Wayland), so it needs your desktop session's
`DISPLAY`. A system service has none, and every clipboard write fails. Run the engine as a
`systemd --user` service tied to your graphical session instead. Install with `install.sh`, then
run this in a terminal of your desktop session:

```sh
mkdir -p ~/.config/systemd/user
cat > ~/.config/systemd/user/nestwork.service <<'UNIT'
[Unit]
Description=Nestwork engine
PartOf=graphical-session.target
After=graphical-session.target

[Service]
ExecStart=%h/.local/bin/nestwork daemon
Restart=on-failure

[Install]
WantedBy=graphical-session.target
UNIT
systemctl --user daemon-reload
systemctl --user enable --now nestwork.service
```

Check that the service has `DISPLAY`:

```sh
systemctl --user show-environment | grep -E '^(DISPLAY|WAYLAND_DISPLAY)='
```

If it is missing, import it and restart the engine:

```sh
systemctl --user import-environment DISPLAY WAYLAND_DISPLAY
systemctl --user restart nestwork.service
```

The import lasts until you log out; to repeat it at each login, add that `import-environment` line
to your session's autostart. Do not write a fixed `DISPLAY=:0` into the unit: the display number
differs between sessions and machines.

Logs: `journalctl --user -u nestwork.service`. To remove it, run
`systemctl --user disable --now nestwork.service` and delete
`~/.config/systemd/user/nestwork.service`.
