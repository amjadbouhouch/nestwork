# Nestwork

A private mesh network for your own machines, built on [Rayfish](https://github.com/rayfish/rayfish).
Machines reach each other directly, so no server of yours has to stay on, and any machine can be
off without cutting off the rest.

With Nestwork you can:

- reach your machines' services as on a home network ([docs/lan-access.md](docs/lan-access.md));
- copy text on one machine and paste it on another;
- send files to another machine ([Send files](#send-files));
- list folders, read files, run commands or open a shell on another machine
  ([Windows peers](docs/exec-windows.md));
- share a local port with your networks, or forward a peer's port to this machine;
- decide which machines may use this one: every other Nestwork engine needs your approval.

It runs on macOS, Linux and Windows. macOS has a menu bar app and Windows a tray app; a Linux
desktop app is planned. Nestwork talks to a running Rayfish daemon (v0.5.21) and never modifies
it.

## Install

macOS and Linux, for your user (no sudo):

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh
```

Windows x64, for your user (no administrator rights), in a normal PowerShell window:

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1 | iex
```

macOS gets `Nestwork.app` and the `nestwork` command (`~/.local/bin`). Linux gets the `nestwork`
command and engine. Windows gets `nestwork.exe` (command and engine) and the tray app
`nestwork-app.exe` in `%LOCALAPPDATA%\Programs\Nestwork`, added to your user `PATH`. To pin a
version, upgrade, uninstall, verify downloads or install Rayfish (`--with-rayfish`,
`-WithRayfish`), see [docs/install.md](docs/install.md).

From source, with Rust (the version in `rust-toolchain.toml`):

```sh
cargo build --release -p nest-cli     # target/release/nestwork
scripts/bundle-app.sh                 # macOS only: target/bundle/Nestwork.app
```

## What is in this repo

- `nestwork`, the command-line tool. `nestwork --help` lists every command.
- The Nestwork engine, a background service that other machines' engines talk to. Run it with
  `nestwork daemon`, or let the app start it.
- `Nestwork.app`, the macOS menu bar app. It sets up Rayfish, creates or joins a network and keeps
  the engine running ([docs/app-install.md](docs/app-install.md)). While one of its windows is open
  it also has a Dock icon; keep it in the Dock to open the window from there.
- `nestwork-app.exe`, the Windows tray app. It starts the engine, and starts it again when it
  stops answering.
- `android/`, a phone app in progress.

## Send files

Nestwork sends files with Rayfish's own file sharing (the offers `ray send` makes and `ray files`
lists). It works like AirDrop: any device on a network you joined can send you files, not only
your own, and each file is saved into your `Downloads` folder as it arrives. With **Require
approval** on, files wait until someone accepts or rejects them.

```sh
nestwork send laptop report.pdf photo.jpg   # send files to `laptop` (queued if it is offline)
nestwork files                              # what waits, what arrived, what is queued or moving
nestwork files approval on                  # files sent here wait for you (off by default)
nestwork files accept 3                     # save file 3 into your Downloads folder
nestwork files reject 4                     # drop file 4 without fetching it
nestwork files cancel 12                    # stop transfer 12 (one being received is dropped)
```

In the app window (macOS, Windows), drop files on a device to send them. The `Files` page has the
Require approval switch, files waiting for you (**Accept**, **Reject**), recent files with **Show
in folder** (it never opens the file) and transfers with **Cancel**. Cancel on the sending device
cannot stop a file the other device is already fetching, so it may still arrive. Cancel on the
receiving device stops and rejects the file.

The Nestwork engine (the app's, or `nestwork daemon`) does the saving, so while no engine runs every
file waits for a click. A file also waits for you when the Downloads volume is short of space, when
its sender sent 100 files this hour, or when its name ends in `.lnk`, `.url`, `.scf`,
`.library-ms`, `.searchconnector-ms`, `.desktop`, `.website` or `.appref-ms`, or holds
direction control characters (`Needs your OK`).

Nestwork marks each file it accepts as downloaded from the network: the macOS quarantine flag
(Gatekeeper asks before a program from it first runs) and the Windows Mark of the Web (SmartScreen
and Office warn). Linux gets no mark. Files that Rayfish saves itself (`ray files auto-accept`,
`ray files accept`) are not marked, and a file shows `Not marked as downloaded` when marking
failed. Nestwork never opens or runs a received file. Sending needs Rayfish operator rights. On
Windows, Rayfish takes files up to 4 GiB.

## Each device's operating system

The app window shows each device's operating system as an icon and as `System: …` in its details.
The device's Nestwork engine reports it on TCP port 47318 of its mesh addresses; Nestwork shows the
answer as given and never guesses from a name. Each engine adds a Rayfish rule per network that
opens port 47318 and nothing else ([docs/lan-access.md](docs/lan-access.md) §4, "The system info
port rule"). That needs Rayfish operator rights, which `install.sh --with-rayfish`,
`install.ps1 -WithRayfish` and the Mac app's Rayfish setup give. Otherwise run
`sudo ray set-operator $USER`, or on Windows `ray set-operator <user>` in an Administrator
PowerShell.

A device shows a plain computer icon when it runs no engine or an older one, when the rule or a
firewall blocks the port, or when either machine is on standby.

- macOS: if the application firewall asks whether the Nestwork engine may accept incoming
  connections, allow it.
- Windows: Windows Firewall needs the installer's `Nestwork-Mesh-In` rule
  ([docs/lan-access.md, §6 Windows](docs/lan-access.md#windows)). If Windows Firewall asks whether
  to allow `nestwork-app.exe` (or `nestwork.exe`), allow it. If you chose Block, delete that block
  rule (same section); it also stops the IPv4 bridge.

## Your device's name

A device that joins with no name given takes its own name, folded to what Rayfish allows
(`Laptop-Pro` becomes `laptop-pro`), or a random word when it has none (phones) or the name is
taken. To rename this device, click **Rename** on `This Mac` / `This PC` in the Nestwork window, or
run `nestwork rename <name>` (all networks, or one with `--network <network>`). The name keeps
letters a-z, digits and `-`, up to 63 characters. Its address `<name>.<network>.ray` changes too,
and the old one stops working. Renaming needs Rayfish operator rights.

## More coordinators

A coordinator holds its network's key: it can add and remove devices. Make another device a
coordinator too, a phone included, so the network keeps working while the first one is off: select
the device in the Nestwork window and click **Make coordinator**, or run:

```
nestwork coordinator add <network> <device>      # give <device> the key of <network>
nestwork coordinator list [<network>]            # every coordinator Rayfish lists
nestwork coordinator cancel <network> <device>   # drop a grant still waiting for <device>
```

An offline device gets the key when it next comes online, and only while this machine is on too.
The dialog and the CLI show the device's short id (`laptop-1 (1a2b3c4d5e)`), so a look-alike name
stands out. Only a coordinator can do this, with Rayfish operator rights.

**This cannot be undone.** Rayfish cannot take the key back, and a coordinator cannot be removed
from the network; only the device itself can leave.

## Development

```sh
scripts/check.sh   # unsafe guard, fmt, clippy -D warnings, all tests
```

Contributor rules are in [AGENTS.md](AGENTS.md) and [REVIEW.md](REVIEW.md). Changes are listed in
[CHANGELOG.md](CHANGELOG.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.
