# Install Nestwork

Every release has an `install.sh` (macOS, Linux) and an `install.ps1` (Windows) next to its
archives. Each installs **that release only**, for your user, without sudo or administrator
rights, and checks what it downloads against the SHA-256 of each archive written into it when
the release was built. Sections 1 to 8 are about `install.sh`; Windows is section 9.

| OS | What | Where |
|---|---|---|
| macOS (Apple silicon, Intel) | `Nestwork.app` (menu bar app and engine) | `/Applications` if your account may write there (admin accounts, the default), else `~/Applications` |
| macOS | `nestwork` command | `~/.local/bin/nestwork` |
| Linux (x86_64, aarch64) | `nestwork` command and engine (static, any distro) | `~/.local/bin/nestwork` |
| Windows (x64; ARM64 runs the x64 build) | `nestwork.exe` command and engine; no app yet | `%LOCALAPPDATA%\Programs\Nestwork\nestwork.exe` (section 9) |

It needs `curl` (or `wget`), `tar` and `sha256sum` (or `shasum`). It never changes `~/.nestwork`
(your engine key, approvals, known peers; it only looks for a running engine's socket there),
except `--uninstall --purge`.

How your machines reach each other's services, like a home network, and what that opens:
[lan-access.md](lan-access.md).

## 1. Install

Latest release:

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh
```

Options go after `sh -s --`, for example:

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh -s -- --modify-path
```

| Option | Does |
|---|---|
| `--cli-only` | macOS: the `nestwork` command only, no app |
| `--modify-path` | adds `~/.local/bin` to `PATH`: one line in `~/.zprofile` (macOS, or Linux with zsh) or `~/.profile` (Linux). Without it the script only prints the line |
| `--with-rayfish` | also installs Rayfish (section 6) |
| `--no-start` | does not open the app or restart the engine afterwards |
| `--uninstall` | section 4 |
| `--purge` | with `--uninstall`: also deletes `~/.nestwork`; asks first unless `--yes` |
| `--help` | lists the options |

On macOS the script then opens Nestwork: the menu bar icon appears, the Nestwork window opens
(with a Dock icon while a Nestwork window is open; the app is menu bar only otherwise) and the
menu's Setup installs Rayfish and the engine ([app-install.md](app-install.md) §3). On Linux run the engine with
`nestwork daemon`, or as a systemd user service in your desktop session (section 10); see
`nestwork --help`.

If the CPU or OS is not one of the above, the script stops before writing anything. In a
Rosetta terminal on an Apple silicon Mac it installs the Apple silicon build.

## 2. Pin a version

The release URL is the version pin: `install.sh` from `vX.Y.Z` only installs X.Y.Z.

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/download/v0.1.0/install.sh | sh
```

## 3. Upgrade and downgrade

Run the one-liner of the version you want.

- Same version already installed: it says so and changes nothing.
- macOS upgrade: it quits the menu bar app, stops the engine LaunchAgent
  (`launchctl bootout gui/<uid>/app.nestwork.Nestwork.engine`), replaces the app (staged beside
  it, then renamed), starts the engine again from the new app and opens the app. A copy in
  `/Applications` that your account cannot write is left alone and the new one goes to
  `~/Applications`; remove the old copy with an admin account.
- Linux upgrade: the binary is replaced in place (a running engine keeps the old code until it
  restarts). A `systemd --user` unit named `nestwork.service`, if you made one, is restarted;
  otherwise restart your `nestwork daemon`.
- Downgrade (an older release's pinned one-liner) works and warns: settings that only the newer
  version knows are dropped when the older one rewrites a file.

## 4. Uninstall

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh -s -- --uninstall
```

It quits the app, stops and removes the two LaunchAgents (`app.nestwork.Nestwork.engine`,
`app.nestwork.Nestwork.app`; a LaunchAgent file with another label is never touched), removes
`Nestwork.app` from `/Applications` and `~/Applications` (only a bundle with the id
`app.nestwork.Nestwork`), `~/.local/bin/nestwork` and the PATH line `--modify-path` added.

`~/.nestwork` stays. Delete it too (this machine then comes back as a new engine; peers see a
changed engine key):

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh -s -- --uninstall --purge
```

It asks on the terminal first; add `--yes` to skip the question (needed without a terminal).
`--purge` also deletes `~/Library/Logs/Nestwork` on macOS. With `NEST_HOME` set, that folder is
not deleted.

Rayfish is never removed (its state may hold a network key). Its own command removes the
service: `sudo ray uninstall` ([app-install.md](app-install.md) §5).

Open networks stay open: their rules are Rayfish's rules, and Rayfish keeps them. Run
`nestwork close <network>` for each open network first ([lan-access.md](lan-access.md) §7).

## 5. Verify before you run

`curl … | sh` runs the script as it arrives. To check it first, download it, verify that the
release workflow built it, then run it:

```sh
curl -fsSLO https://github.com/amjadbouhouch/nestwork/releases/download/v0.1.0/install.sh
gh attestation verify install.sh --repo amjadbouhouch/nestwork
sh install.sh
```

`gh attestation verify` checks the GitHub Actions build provenance of any release file
(archives, `install.sh`, `SHA256SUMS`). `SHA256SUMS` lists every file:
`shasum -a 256 -c SHA256SUMS --ignore-missing` (`sha256sum` on Linux).

What the hashes prove: the script and the archives come from the same GitHub release, so the
SHA-256 check catches a corrupt or cut-off download, not a compromised account. The attestation
ties a file to this repository's release workflow. A download cut off midway runs nothing: every
step is a function and the last line starts them.

## 6. Rayfish (`--with-rayfish`)

Nestwork needs Rayfish (the version the release notes name) running as a system service.

- **macOS:** the app's Setup does it with one password dialog. `--with-rayfish` does the same
  from the terminal: `sudo` asks for your password **once** and runs, as root and with an empty
  environment, the exact script the app runs (built into `install.sh` at release time). It
  downloads the pinned Rayfish binary, checks its SHA-256, installs it into a root-owned
  directory, runs `ray install` and `ray set-operator <your uid>`. Only your numeric user id
  reaches it. Skipped when `Rayfish.app` is installed. Refused when run as root (the operator
  must be your account).
- **Linux:** the script does not use sudo. It prints the steps for this machine (glibc or the
  static musl build, picked like Rayfish's own installer), with the pinned SHA-256; run them
  yourself:

  ```sh
  cd "$(mktemp -d)"
  curl -fLO --proto '=https' https://github.com/rayfish/rayfish/releases/download/v<version>/ray-linux-x86_64
  echo '<pinned sha256>  ray-linux-x86_64' | sha256sum -c -
  sudo install -o root -g root -m 0755 ray-linux-x86_64 /usr/local/bin/ray
  sudo /usr/local/bin/ray install
  sudo /usr/local/bin/ray set-operator <your uid>
  ```

  `ray install` writes and starts the service for your init system (systemd, OpenRC or SysV).

## 7. macOS Gatekeeper

The app is signed ad hoc, not notarized. `install.sh` downloads with `curl`, which sets no
quarantine flag, so the app opens without a Gatekeeper prompt. A tarball downloaded in a browser
is quarantined: move `Nestwork.app` to Applications first, then allow it once (System Settings →
Privacy & Security → **Open Anyway**); see [app-install.md](app-install.md) §6.

## 8. By hand

Each release lists `nestwork-vX.Y.Z-<os>-<arch>.tar.gz` (`macos-arm64`, `macos-x86_64`,
`linux-x86_64`, `linux-aarch64`). Unpack it, put `bin/nestwork` on your `PATH`, and on macOS
move `Nestwork.app` to `/Applications`. Windows: `nestwork-vX.Y.Z-windows-x86_64.zip` holds
`nestwork.exe` and the license files; unpack it and put its folder on your `PATH`.

## 9. Windows (`install.ps1`)

Windows 10 or 11 on x64. Windows on ARM64 gets the x64 build (Windows runs it by emulation;
the installer says so); other processors are refused before anything is written. It runs in
Windows PowerShell 5.1 (built in) and PowerShell 7. Use a **normal** PowerShell window: in a
window opened with "Run as administrator" it stops and changes nothing, because Nestwork
installs for your own account. It never asks for administrator rights, except with
`-WithRayfish`, which asks once (below). It installs the command line `nestwork` and the tray
app, Nestwork (`nestwork-app.exe`).

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1 | iex
```

This version only (the URL is the pin, as in section 2):

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/download/v0.2.0/install.ps1 | iex
```

What it does:

- Downloads `nestwork-vX.Y.Z-windows-x86_64.zip` into a new folder in `%TEMP%`, checks its
  SHA-256 (a mismatch installs nothing), unpacks it and deletes the temp folder.
- Puts `nestwork.exe`, `nestwork-app.exe`, `LICENSE-MIT`, `LICENSE-APACHE` and
  `THIRD-PARTY-LICENSES.html` into `%LOCALAPPDATA%\Programs\Nestwork\`.
- Adds that folder to your **user** `PATH` once (an entry already there is not added again), and
  to the current window. New terminals find `nestwork`. If another `nestwork.exe` comes first on
  `PATH`, it warns.
- Adds a Start menu shortcut, `Nestwork`, for your account
  (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Nestwork.lnk`), which starts the tray app
  and opens its window when WebView2 is installed (when the app already runs, it asks the running
  app to open its window).
  A `Nestwork.lnk` already there that starts something else is left alone (it warns). When
  `APPDATA` is not set to a folder (on a drive or a share), there is no shortcut and one warning;
  the rest of the install (and `-Uninstall`) goes on.
- Turns on **Open at login** the first time it installs the app into that folder: the same value
  the app's `Open at login` row writes, `Nestwork` under your Run key
  (`HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`), with the data
  `"<folder>\nestwork-app.exe" --autostart`. A `Nestwork` value that Nestwork did not write is
  never changed (it warns, and Open at login stays off); one that starts another copy of
  `nestwork-app.exe` is pointed at this one, as the app itself does when it starts. Later runs
  (upgrades) leave Open at login as you set it in the app's menu. `-NoAutostart` skips it (the
app, once started, still points a value that starts another copy of the app at itself, as it
does at every start).
- Starts the tray app at the end, which opens the Nestwork window (`-NoStart` skips it; so does a
  session with no desktop, such as a service) and looks at it 2 seconds later: still running,
  exited at once with code 0 (which the app does when a Nestwork app already runs for your
  account, after asking that app to open its window), or exited with another code
  (it warns and names `%LOCALAPPDATA%\Nestwork\Logs\app.log`). The app starts the engine when
  the engine does not answer
  (docs/manual-tests.md section 22). `nestwork daemon` still runs the engine without the app.
- Windows Firewall: your machines reach this computer through one rule, `Nestwork-Mesh-In`
  (inbound, from and to mesh addresses `200::/7` only, every port, no edge traversal). The
  installer never changes the firewall without administrator rights. With `-WithRayfish`, when
  Rayfish needs the administrator prompt, that same prompt adds the rule too (below). When
  Rayfish is already right there is no prompt; then, as without `-WithRayfish`, the installer
  checks read only whether the rule is there and, if it is not (or it cannot tell), prints the
  fixed script to run once in PowerShell opened as Administrator. `nestwork status` and
  `nestwork open` print the same script when the firewall may block your machines.

Same version already installed (both `nestwork.exe` and `nestwork-app.exe` report it): it says
so and replaces nothing; it only deletes old copies left by an earlier upgrade (below), puts the
`PATH` entry and the Start menu shortcut back if they are missing, and starts the app (a second
copy of the app opens the running app's window and exits at once when one already runs). Upgrade: it stops your own programs that
run from `%LOCALAPPDATA%\Programs\Nestwork` (the tray app, the engine it started, a
`nestwork daemon`, a `nestwork shell`), by process id (the tray app first, so it cannot start its
engine again in between), and replaces `nestwork.exe` and
`nestwork-app.exe`. Then it starts the app again, which starts the engine; with `-NoStart` it
tells you how to start them. For other programs it says how many it stopped. If such a program
cannot be stopped, the running file is renamed `<name>.old` (or `<name without .exe>-<random>.old`
when that name is taken), the new one takes its place, and the old file is deleted the next time
the installer runs. When a tray app from that folder (not only its engine) is still running
afterwards, the old app keeps running: the installer does not start the new one and tells you to
restart the app (`Quit Nestwork` in its menu, then Nestwork from the Start menu). When only the
old file is still in use (by the engine, or by another program), it says so and starts the new
app. Downgrade works and warns, as in section 3.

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

A variable stays set in that window; `Remove-Item Env:NESTWORK_UNINSTALL` clears it. The
one-liner never closes the window: its exit code (0 done, 1 error, 2 usage) is in
`$LASTEXITCODE`. Saved as a file and run with `-File`, it exits with that code.

**Uninstall** (`-Uninstall`; `-NoAutostart` and `-NoStart` do not go with it): stops your
programs that run from the install folder (the tray app and its engine too), by process id,
removes `%LOCALAPPDATA%\Programs\Nestwork` and its `PATH` entry, the Start menu shortcut when it
starts that folder's `nestwork-app.exe`, and the Open at login value when it starts that same
file (a value that starts another copy of the app, or that Nestwork did not write, stays). `%USERPROFILE%\.nestwork`
stays (engine key, approvals). With `-Purge` it asks first (`[y/N]`; only `y`, `Y`, `yes` or `YES` deletes)
and removes nothing unless you say yes; where it cannot ask (no console, as in a scheduled
task), it stops unless you add `-Yes` (or `NESTWORK_YES=1`). A link inside that folder is removed
without touching what it points to. With `NEST_HOME` set, that folder is not deleted. Running
it again is harmless. Rayfish stays installed; remove it with Settings > Apps > Installed apps >
Rayfish > Uninstall. The firewall rule `Nestwork-Mesh-In` stays too: unless the installer finds
it gone, it prints the fixed line that removes it (only a rule of that name in group `Nestwork`),
to run once in PowerShell opened as Administrator; running it twice is harmless. When it cannot
check (for example, a standard account may not read firewall rules), it prints that line too.

**Rayfish** (`-WithRayfish`, x64 only): first, without administrator rights, it looks at
`%ProgramFiles%\Rayfish\ray.exe` and the `rayfish` service.

- The version this release names (or a newer one), running, and your account may control it
  (checked with a read-only `ray invite … list`): nothing to do, no prompt.
- Running, but Rayfish says your account may not control it: the prompt below only runs
  `ray set-operator <your account>`.
- Running, but the check gets no clear answer: no prompt; it prints how to run
  `ray set-operator` yourself.
- An older version: it updates it. A newer version: it warns and leaves it alone (never a
  downgrade).
- The version this release names or a newer one, installed but stopped: the prompt below only
  starts the service (at most 30 seconds to ask, then at most 30 seconds to wait for it). If your account still may not control it afterwards, it
  says so; run the installer again with `-WithRayfish` to give it access.
- `ray.exe` is there but `ray --version` cannot be read: it stops (exit 1) and changes nothing.

Otherwise Windows asks **once** for administrator permission (the prompt names Windows
PowerShell). The elevated part is a fixed script built into `install.ps1` at release time; it
gets only your account's SID (local, domain or Microsoft Entra ID; checked before and inside
it) and one fixed word for what to do. No file of yours is run. To install or update, it:

1. Makes `%ProgramData%\Nestwork\setup\<random>`, which only SYSTEM and Administrators can
   change. If `%ProgramData%\Nestwork` or its `setup` folder already exists as a link, or is
   owned by anyone else, it stops.
2. Downloads Rayfish's `ray-windows-x86_64.msi` there (at most 5 minutes for the whole
   download) and checks its pinned SHA-256 (a mismatch installs nothing).
3. Runs `msiexec /i … /qn /norestart` (at most 15 minutes; a "restart needed" result counts as
   done). Its log is `%ProgramData%\Nestwork\setup\msiexec.log`: kept, and named in the error,
   when the install fails or runs out of time; deleted after a good install.
4. Runs `ray set-operator <your account>`, so your account may control Rayfish, and waits up to
   30 seconds for the service to run. Rayfish has one operator account: this replaces any other
   account that controlled it (the same holds for the prompt that only gives access).
5. Deletes the download folder.

In every case, once Rayfish is set up (installed, updated, started or given to your account),
the same run adds the firewall rule `Nestwork-Mesh-In`, or updates it in place when an earlier
run made it (never a second copy). If a rule of that name that Nestwork did not make (another
group) is in the way, it changes nothing and says so; the installer still reports Rayfish's
result, then the rule's error and the script to run as Administrator to see why (exit 1). When
the elevated part fails before Rayfish is set up, the rule is not touched.

The installer waits up to 30 minutes for the elevated part. If you close the prompt or answer
No, it says so and exits 1; Nestwork itself stays installed. Run the installer again with
`-WithRayfish` to retry. When something fails, the message says which step (download, checksum,
msiexec, set-operator, service start; for a service that does not start, look in Event Viewer
under Windows Logs, System).

What the elevated part protects against, and what it cannot: it runs Windows PowerShell with no
profile, and before anything else it points its module path at the built-in modules only and
its program path at `System32` and PowerShell's own folder, so commands or modules placed in
your own folders cannot run with administrator rights. It cannot protect against a program that
already runs as your account and waits for the prompt: Windows does not treat the "Yes" prompt
of an administrator account as a security boundary, and such a program can also reach the
elevated PowerShell in other ways (for example the `COR_PROFILER` environment variables). If
you do not trust what runs in your account, do not use `-WithRayfish`; install Rayfish yourself
as below.

Without `-WithRayfish`, install Rayfish yourself from its release (`ray-windows-x86_64.msi`, the
version the release notes name), then in PowerShell opened as Administrator:
`& "$env:ProgramFiles\Rayfish\ray.exe" set-operator <account>`, where `<account>` is what
`whoami` prints in your normal window.

**Verify before you run** (as in section 5):

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/download/v0.2.0/install.ps1 -OutFile install.ps1
gh attestation verify install.ps1 --repo amjadbouhouch/nestwork
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

`-ExecutionPolicy Bypass` applies to that one `powershell` process. A download cut off midway
runs nothing: the whole script is one function, called on its last line.

## 10. Linux: the engine as a user service

The engine sets and reads the clipboard through X11 (Wayland desktops provide X11 through
XWayland), so it needs the desktop session's `DISPLAY` in its environment. A system service, or
a user service started without the session's environment, has neither `DISPLAY` nor
`WAYLAND_DISPLAY`: every clipboard write there fails. The engine's log then names the
clipboard error, and a machine that pushes to it (running a Nestwork with this change) is told
that this engine reports no graphical session (both variables unset or empty).

Run it as a `systemd --user` service tied to the graphical session: it starts with the session,
stops with it, and gets the session's environment from the user manager. Install with
`install.sh` first (it puts `nestwork` in `~/.local/bin`), then, in a terminal of your desktop
session:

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

`PartOf=` and `WantedBy=graphical-session.target` are the pattern systemd documents for user
services that belong to a graphical session (`man systemd.special`, `graphical-session.target`).
The service sees the user manager's environment, not your terminal's. Check that it has
`DISPLAY`:

```sh
systemctl --user show-environment | grep -E '^(DISPLAY|WAYLAND_DISPLAY)='
```

If `DISPLAY` is missing there (some desktop sessions do not pass it to the user manager), import
it from a terminal of the session and restart the engine (`man systemctl`,
`import-environment`):

```sh
systemctl --user import-environment DISPLAY WAYLAND_DISPLAY
systemctl --user restart nestwork.service
```

The import lasts until you log out; to repeat it at each login, add the same
`systemctl --user import-environment DISPLAY WAYLAND_DISPLAY` line to your session's autostart.
Do not write a fixed `DISPLAY=:0` into the unit: the display number differs between sessions and
machines.

`install.sh` restarts a running `nestwork.service` user unit after an upgrade (section 3).
Logs: `journalctl --user -u nestwork.service`. Stop and remove:
`systemctl --user disable --now nestwork.service`, then delete
`~/.config/systemd/user/nestwork.service`.
