# Nestwork.app: build, install, upgrade, uninstall

The macOS menu bar app (`crates/nest-app`). v1 is for your own Macs: a local build, ad-hoc
signed, not notarized (plan-menubar §10). The `nestwork` CLI is separate; the app does not
install it.

What runs where:

| Piece | Runs as | Started by |
|---|---|---|
| Menu bar app (`Nestwork.app/Contents/MacOS/Nestwork`) | you | you, or "Open at login" (LaunchAgent `app.nestwork.Nestwork.app`, which passes `--autostart`: no window opens) |
| Nestwork engine (same executable, `--engine`) | you | LaunchAgent `app.nestwork.Nestwork.engine` (starts at login, restarts after a crash) |
| Rayfish 0.5.21 (standalone daemon) | root | LaunchDaemon `com.rayfish.vpn`, written by `ray up` |

"Quit Nestwork" quits the menu only. The engine keeps running and peers still reach this Mac.

## 1. Build

On the Mac, in this repo:

```sh
scripts/bundle-app.sh
```

It runs `cargo build --release -p nest-app` (under `nice`), assembles
`<target dir>/bundle/Nestwork.app` (normally `target/bundle/Nestwork.app`; with `CARGO_TARGET_DIR`
set, under that directory), signs it ad hoc and prints the path. Running it again replaces the
bundle. It needs no sudo, no tauri-cli and no npm, and it installs nothing. On Linux it prints a
line and exits 2.

Options (the release workflow uses both): `--target x86_64-apple-darwin` (or
`aarch64-apple-darwin`) builds for that Mac instead of this one (`rustup target add <triple>`
first); `--out <dir>` puts `Nestwork.app` in `<dir>` instead of `<target dir>/bundle`.

Check the result (optional):

```sh
app=target/bundle/Nestwork.app
codesign --verify --deep --strict "$app" && echo signed
plutil -lint "$app/Contents/Info.plist"
defaults read "$app/Contents/Info" CFBundleIdentifier   # app.nestwork.Nestwork
```

Do not start the app from `target/bundle`: the engine LaunchAgent would point into the build
directory. (If you did, starting it from `/Applications` later rewrites the LaunchAgents to the
new path.)

## 2. Install

1. If an older Nestwork runs: menu bar icon → **Quit Nestwork**.
2. Copy the bundle to `/Applications` (replaces the old copy):

   ```sh
   rm -rf /Applications/Nestwork.app
   ditto target/bundle/Nestwork.app /Applications/Nestwork.app
   ```

   Dragging it to Applications in Finder does the same.
3. Open `/Applications/Nestwork.app` (Finder, or `open /Applications/Nestwork.app`).

A local build has no quarantine flag, so Gatekeeper does not stop it. See section 6 for a copy
that came from another Mac.

## 3. First run

1. A menu bar icon appears (three joined dots) and the Nestwork window opens. While a Nestwork
   window is open, Nestwork also has a Dock icon, a Cmd-Tab entry and an app menu; when the last
   window closes it goes back to the menu bar only. Right-click the Dock icon → Options → **Keep
   in Dock** to keep it there: a click on it then opens the Nestwork window, whether the app is
   running or not. Only one copy runs per user; a second start opens the running copy's window
   and exits. A start by "Open at login" opens no window.
2. Click the icon. What the menu shows depends on Rayfish:
   - No Rayfish: `Rayfish is not installed` and **Set up Rayfish…**.
   - Rayfish installed but stopped: `Rayfish is not running` and **Start Rayfish…**.
   - An older Rayfish: `Rayfish <version> is older than this Nestwork supports (0.5.21)` and **Update Rayfish…**.
   - The Rayfish app (`/Applications/Rayfish.app`): `The Rayfish app manages this connection` and
     **Open Rayfish**. Nestwork then never installs the standalone daemon (the two would fight)
     and the `Connected` toggle is off limits; connect in the Rayfish app.
   - Rayfish 0.5.21 running: the network, your devices, and `Nestwork engine is not running` with
     **Restart engine** until the engine LaunchAgent is installed.
3. **Set up Rayfish…** (or Start/Update) opens the Setup window. Its button (**Install Rayfish…**,
   **Update Rayfish…**, **Start Rayfish…**, **Grant access…**) shows **one** macOS password dialog. The
   dialog text names Nestwork, for example:
   `Nestwork wants to install Rayfish 0.5.21, the network service it uses, and let your account control it.`
   With your password, a fixed script that is built into the app runs as root. Nothing you type
   reaches it except your numeric user id. For an install or update it:
   - downloads `ray-macos-aarch64` or `ray-macos-x86_64` v0.5.21 from Rayfish's GitHub release into a
     root-only temp folder;
   - checks its SHA-256 against the hash built into Nestwork and stops if it differs;
   - installs it as `/usr/local/bin/ray` (or `/Library/Application Support/Nestwork/bin/ray` when
     `/usr/local/bin` is not safe: not root-owned, or writable by other users);
   - runs `ray up` (writes and loads `/Library/LaunchDaemons/com.rayfish.vpn.plist`) and
     `ray set-operator <your uid>`, so your account can create, join and toggle without a password.

   **Start** only loads the existing Rayfish LaunchDaemon; **Grant access** only runs `ray set-operator`.
   Cancel the dialog and nothing changes (the window says `Nothing was changed.`).
4. Create a network (default name `home`) or join one with an invite code from a coordinator.
5. The Setup window then installs the engine LaunchAgent (`Starting the Nestwork engine…`) and
   ends on `All set`.
6. Optional: menu → **Open at login**.

On a Mac where Rayfish 0.5.21 already runs and you are its operator, no password is asked: the
menu works at once; **Restart engine** installs the engine LaunchAgent.

## 4. Upgrade

1. Build the new version (section 1).
2. Menu → **Quit Nestwork**, then copy it over the old one (section 2, step 2), then open it.
   The engine LaunchAgent still runs the old engine (the menu offers **Restart engine** only while
   the engine is down). Restart it on the new executable:

   ```sh
   launchctl kickstart -k gui/$(id -u)/app.nestwork.Nestwork.engine
   ```

   (Moving the app to a new path is detected when the app starts: the LaunchAgents are rewritten
   and the engine reloaded, so no kickstart is needed then.)
3. A Nestwork release that needs a newer Rayfish shows `Rayfish <version> is older than this
   Nestwork supports (…)` and **Update Rayfish…** (one password dialog). Nestwork never
   downgrades Rayfish: a newer Rayfish shows `… is newer than this Nestwork supports (…)`; upgrade
   Nestwork then.

## 5. Uninstall

Nestwork (no password needed):

1. Menu → **Quit Nestwork**.
2. Stop and remove the two LaunchAgents (engine, and "Open at login"). A `bootout` that prints
   `No such process` / `Boot-out failed: 3` just means that agent was not loaded.

   ```sh
   launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.engine
   launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.app
   rm -f ~/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist \
         ~/Library/LaunchAgents/app.nestwork.Nestwork.app.plist
   ```

3. Remove the app: `rm -rf /Applications/Nestwork.app`.
4. Optional: logs, `rm -rf ~/Library/Logs/Nestwork`.

`~/.nestwork` (engine key, approvals, known peers) is kept. Delete it yourself only
if you want this Mac to come back as a new engine: peers will then see a changed engine key.

Rayfish (optional, needs sudo; Rayfish's own command):

```sh
sudo ray uninstall    # unloads and removes /Library/LaunchDaemons/com.rayfish.vpn.plist
sudo rm /usr/local/bin/ray   # or /Library/Application Support/Nestwork/bin/ray
```

`ray uninstall` (rf:src/cli/args.rs:238-239, rf:src/cli/update.rs:573-620) removes only the service.
Rayfish's identity and network state (`/var/root/Library/Application Support/rayfish`) stay;
deleting them on a coordinator loses the network. Rayfish's docs cover a full removal.

## 6. Gatekeeper

- **Built on this Mac:** no quarantine flag; it opens normally.
- **Copied or downloaded from elsewhere** (AirDrop, browser, chat): macOS marks it quarantined and
  refuses an ad-hoc signed app. Right-click → **Open** → **Open**, or on macOS 15 and later: open it
  once, then System Settings → Privacy & Security → **Open Anyway**. Move it to `/Applications`
  **before** the first open: a quarantined app started from Downloads runs from a temporary
  "App Translocation" path, and Nestwork refuses to set up its LaunchAgents from there
  (`Move Nestwork to Applications first, then open it again from there.`).
- Sharing the app with other people needs a Developer ID signature and notarization (a later task).

## 7. Logs

| What | Where |
|---|---|
| Engine (LaunchAgent) | `~/Library/Logs/Nestwork/engine.log` |
| Menu app started by "Open at login" | `~/Library/Logs/Nestwork/app.log` |
| Menu app started from Finder | not kept (launchd drops its output) |
| Rayfish daemon | `/var/log/rayfish.log` |

Nestwork logs never contain invite codes, keys, clipboard text or file contents.
Is the engine loaded? `launchctl print gui/$(id -u)/app.nestwork.Nestwork.engine | head`.
