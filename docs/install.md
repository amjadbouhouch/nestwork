# Install Nestwork (macOS and Linux)

Every release has an `install.sh` next to its archives. It installs **that release only**, for
your user, without sudo, and checks what it downloads against the SHA-256 of each archive written
into it when the release was built. Windows gets `install.ps1` later.

| OS | What | Where |
|---|---|---|
| macOS (Apple silicon, Intel) | `Nestwork.app` (menu bar app and engine) | `/Applications` if your account may write there (admin accounts, the default), else `~/Applications` |
| macOS | `nestwork` command | `~/.local/bin/nestwork` |
| Linux (x86_64, aarch64) | `nestwork` command and engine (static, any distro) | `~/.local/bin/nestwork` |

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

On macOS the script then opens Nestwork: the menu bar icon appears and its Setup installs
Rayfish and the engine ([app-install.md](app-install.md) §3). On Linux run the engine with
`nestwork daemon` (a user service comes later); see `nestwork --help`.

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
move `Nestwork.app` to `/Applications`.
