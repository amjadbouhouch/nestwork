# Nestwork.app: build, install, upgrade, uninstall

The macOS menu bar app (`crates/nest-app`). Releases ship it, and `install.sh` installs, upgrades
and removes it ([install.md](install.md)). This page covers building it yourself and the first
run. The app is signed ad hoc, not notarized, and does not install the `nestwork` command.

| Piece | Runs as | Started by |
|---|---|---|
| Menu bar app (`Nestwork.app/Contents/MacOS/Nestwork`) | you | you, or "Open at login" (LaunchAgent `app.nestwork.Nestwork.app`; no window opens) |
| Nestwork engine (same executable, `--engine`) | you | LaunchAgent `app.nestwork.Nestwork.engine` (starts at login, restarts after a crash) |
| Rayfish 0.5.21 (standalone daemon) | root | LaunchDaemon `com.rayfish.vpn`, written by `ray up` |

"Quit Nestwork" quits the menu only. The engine keeps running and peers still reach this Mac.

## 1. Build

On the Mac, in this repo:

```sh
scripts/bundle-app.sh
```

It builds `target/bundle/Nestwork.app` (under `CARGO_TARGET_DIR` when set), signs it ad hoc and
prints the path. It needs no sudo and installs nothing. `--target <triple>` builds for another Mac
(`x86_64-apple-darwin` or `aarch64-apple-darwin`; run `rustup target add <triple>` first), and
`--out <dir>` picks the output folder.

Do not start the app from `target/bundle`: the engine LaunchAgent would point into the build
folder. Starting it later from `/Applications` fixes that.

## 2. Install

1. If an older Nestwork runs: menu bar icon → Quit Nestwork.
2. Copy the bundle to `/Applications` (or drag it there in Finder):

   ```sh
   rm -rf /Applications/Nestwork.app
   ditto target/bundle/Nestwork.app /Applications/Nestwork.app
   ```

3. Open `/Applications/Nestwork.app`.

## 3. First run

1. A menu bar icon (three joined dots) appears and the Nestwork window opens. While a window is
   open, Nestwork also has a Dock icon; right-click it → Options → Keep in Dock to keep it there.
   Only one copy runs per user.
2. The menu shows what Rayfish needs: **Set up Rayfish…**, **Start Rayfish…** or
   **Update Rayfish…**. If the Rayfish app (`/Applications/Rayfish.app`) is installed, Nestwork
   never installs the standalone daemon (the two would fight); connect in the Rayfish app.
3. The Setup window shows one macOS password dialog that names Nestwork, for example:
   `Nestwork wants to install Rayfish 0.5.21, the network service it uses, and let your account control it.`
   With your password, a fixed script built into the app runs as root. Nothing you type reaches it
   except your numeric user id. It downloads Rayfish v0.5.21 from Rayfish's GitHub release, checks
   its SHA-256 against the hash built into Nestwork (and stops if it differs), installs it as
   `/usr/local/bin/ray` (or `/Library/Application Support/Nestwork/bin/ray` when `/usr/local/bin`
   is not root-owned or is writable by others), and runs `ray up` and
   `ray set-operator <your uid>`. Cancel the dialog and nothing changes.
4. Create a network (default name `home`) or join one with an invite code from a coordinator.
5. Setup starts the engine and ends on `All set`.
6. Optional: menu → Open at login.

If Rayfish 0.5.21 already runs and you are its operator, no password is asked.

## 4. Upgrade

With `install.sh`, run the one-liner again ([install.md](install.md) §3). With your own build,
quit Nestwork, copy the new build over the old one (section 2), open it, and restart the engine:

```sh
launchctl kickstart -k gui/$(id -u)/app.nestwork.Nestwork.engine
```

When a release needs a newer Rayfish, the menu shows **Update Rayfish…**. Nestwork never
downgrades Rayfish; if Rayfish is newer than Nestwork supports, upgrade Nestwork.

## 5. Uninstall

`install.sh --uninstall` does steps 1 to 3 ([install.md](install.md) §4). By hand:

1. Menu → Quit Nestwork.
2. Stop and remove the two LaunchAgents (`No such process` just means one was not loaded):

   ```sh
   launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.engine
   launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.app
   rm -f ~/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist \
         ~/Library/LaunchAgents/app.nestwork.Nestwork.app.plist
   ```

3. `rm -rf /Applications/Nestwork.app`
4. Optional, the logs: `rm -rf ~/Library/Logs/Nestwork`.

`~/.nestwork` (engine key, approvals, known peers) stays. Delete it only if you want this Mac to
come back as a new engine; peers will then see a changed engine key.

Rayfish (optional, needs sudo):

```sh
sudo ray uninstall    # unloads and removes /Library/LaunchDaemons/com.rayfish.vpn.plist
sudo rm /usr/local/bin/ray   # or /Library/Application Support/Nestwork/bin/ray
```

`ray uninstall` removes only the service. Rayfish's identity and network state
(`/var/root/Library/Application Support/rayfish`) stay. Deleting them on a coordinator loses the
network.

## 6. Gatekeeper

- Built on this Mac, or installed by `install.sh`: no quarantine flag, so it opens normally.
- Copied or downloaded from elsewhere (AirDrop, browser, chat): macOS quarantines it and refuses an
  ad-hoc signed app. Move it to `/Applications` before the first open, then right-click → Open →
  Open (on macOS 15 and later: open it once, then System Settings → Privacy & Security → Open
  Anyway). Started from Downloads, it runs from a temporary path and Nestwork refuses to set up its
  LaunchAgents (`Move Nestwork to Applications first, then open it again from there.`).

## 7. Logs

| What | Where |
|---|---|
| Engine (LaunchAgent) | `~/Library/Logs/Nestwork/engine.log` |
| Menu app started by "Open at login" | `~/Library/Logs/Nestwork/app.log` |
| Menu app started from Finder | not kept |
| Rayfish daemon | `/var/log/rayfish.log` |

Nestwork logs never contain invite codes, keys, clipboard text or file contents. To see whether the
engine is loaded: `launchctl print gui/$(id -u)/app.nestwork.Nestwork.engine | head`.
