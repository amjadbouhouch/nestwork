# Nestwork

A private mesh network for your own machines, built on [Rayfish](https://github.com/rayfish/rayfish).
No server of your own has to stay on: machines reach each other directly, and any of them can be
off without cutting off the rest.

On top of the network, Nestwork lets you:

- let your machines reach each other's services, like a home network
  ([docs/lan-access.md](docs/lan-access.md));
- copy text on one machine and paste it on another;
- send files to another machine, where they wait until someone accepts them (see below);
- list folders, read files, run commands or open a shell on another machine;
- share a local port with your networks, or forward a peer's port to this machine;
- decide which machines may use this one: every other Nestwork engine needs your approval.

## What is in this repo

- `nestwork`: the command-line tool (`nestwork --help` lists every command).
- The Nestwork engine, a background service (`nestwork daemon`, or started by the app at login)
  that other machines' engines talk to.
- `Nestwork.app`: a macOS menu bar app that sets up Rayfish, creates or joins a network and keeps
  the engine running ([docs/app-install.md](docs/app-install.md)). While one of its windows is
  open it also has a Dock icon, which you can keep in the Dock to open the window from there.

Supported today: macOS, Linux and Windows (command line and engine), macOS (menu bar app) and
Windows (tray app). A Linux desktop app is planned.

Nestwork talks to a running Rayfish daemon (v0.5.21) and never modifies it.

## Send files

Nestwork sends files with Rayfish's own file sharing, the same offers that `ray send` makes and
`ray files` lists. It works like AirDrop between devices on your networks: a file you send is saved
into the other device's `Downloads` folder as it arrives, without a click there, unless that device
has **Require approval** on; then it waits there until someone accepts or rejects it. Every device
on a network you joined can send you files this way, not only your own.

```sh
nestwork send laptop report.pdf photo.jpg   # send files to `laptop` (queued if it is offline)
nestwork files                              # what waits, what arrived, what is queued or moving
nestwork files approval on                  # files sent here wait for you (off by default)
nestwork files accept 3                     # save file 3 into your Downloads folder
nestwork files reject 4                     # drop file 4 without fetching it
nestwork files cancel 12                    # stop transfer 12 (one being received is dropped)
```

In the app window (macOS, Windows), drop files on a device in the list, or on the window while a
device is shown, and they are sent at once; each file gets one line (`Sent`, `Waiting for laptop
to accept`, `Queued: laptop is offline`, errors in red), a progress bar while it moves and
**Cancel** while Rayfish still has it. Dropped on `This Mac` / `This PC`, the `Files` page or
`Add a device`, files are kept with a choice of where to send them. The **Files** page has the
**Require approval** switch, lists what waits for you with **Accept** and **Reject** (and why a
file was not saved on its own), the files received recently with **Show in folder** (which selects
the file in Finder or File Explorer, never opens it), and transfers with progress; the menu shows
`N files waiting…` and `Received <name>` for a file received in the last hour.

**Cancel** on the sending device cannot stop a file the other device is already fetching: Rayfish
drops only the sender's copy, so the file may still arrive (the line reads `Canceled. <device> may
still get it`). **Cancel** on the receiving device stops it: a file being received has **Cancel**
under Transfers (and `nestwork files cancel <id>`), which stops it and rejects it, so it is not
saved and the engine does not take it again, also after a restart (it keeps a short list of
canceled files, `files-canceled.toml` in the Nestwork home, and rejects them again until Rayfish
drops them); if the reject fails, the file waits under `Waiting for you` with the reason. A file
that finished first stays saved. A file from the same device with the same name and size that
arrives while the canceled one stops, or in the 5 minutes after, is not saved on its own either: it
waits with `Like a file you canceled`.

Receiving without a click is done by the Nestwork engine (the app's, or `nestwork daemon`), so
files wait for a click while no engine runs. The engine looks at most every 3 s and saves at most
two files at once (a sender that stalls keeps its slot until Rayfish gives up on it), never while
Rayfish is on standby. A file that only waits for one of those two slots is `Queued`: it is listed
under Transfers with **Cancel** (which rejects it, and the engine never takes it after), is not
counted as waiting for you, and is saved when a slot frees (`nestwork files` lists it under
`Queued`). It needs twice the file's size (as the sender says: Rayfish fetches into its own store,
then copies into Downloads) plus 2 GiB free on the Downloads volume, after what the receives
already running may still write; otherwise the file waits with `Not enough free space` and is
checked again. At most 100 files per sender per hour are saved on their own (empty files
count); the rest wait with `Too many files from <device> this hour`. These always wait for a click,
with `Needs your OK`: names ending in `.lnk`, `.url`, `.scf`, `.library-ms`,
`.searchconnector-ms`, `.desktop`, `.website` or `.appref-ms` (any case, also followed by dots or
spaces), and names with right-to-left or other direction control characters. Each offer is tried
once per engine run; when Rayfish refuses it, it waits with the reason. Require approval is kept
per user in `files.toml` in the Nestwork home, a private file like the rest. Missing means off. A
file that is refused (not private, a link) or unreadable means on: nothing is saved on its own. A
file that is not valid TOML means off. Setting the switch again writes a fresh file.

Accepted files go into your `Downloads` folder (`<home>/Downloads`; on Windows a Downloads folder
moved elsewhere is not followed). Nestwork marks every file it accepted, on its own or by a click,
as downloaded from the network: the macOS quarantine flag (Gatekeeper asks before a program from it
first runs) and the Windows Mark of the Web (`Zone.Identifier`, Internet zone: SmartScreen and
Office warn); nothing on Linux. The mark is written right after Rayfish says the file is saved, so
for that moment the file is in Downloads unmarked. A file still being received when the accept
stops waiting (30 s), whether the engine, the app or `nestwork files accept` accepted it, is marked
by the engine within 3 s of Rayfish listing it done, in the folder that accept named (not while no
engine runs; then the app and the CLI say so). Files Rayfish saves on its own
(`ray files auto-accept`) or that `ray files accept` saves are not marked. A file that could not be
marked shows `Not marked as downloaded`; a receive the engine loses sight of (Rayfish restarted
it, or the engine restarted while it ran) is only counted in the engine's log, so check such a
file by hand. Received files are never opened or run by Nestwork.
Sending needs Rayfish operator rights, like `ray send`; on Windows Rayfish takes files up to
4 GiB.

## Each device's operating system

The app window shows each device's operating system as an icon next to its name, in the device
list and in its details (an apple for macOS, four panes for Windows, a penguin for Linux), and as
`System: …` in its details, as reported by that device's Nestwork engine. Every engine answers
this one question on its own mesh addresses, TCP port 47318, and asks each device when Rayfish
shows it connected (at most once a minute per device). Each engine adds a Rayfish firewall rule
per network that lets that network's machines reach port 47318 and nothing else; this needs
Rayfish operator rights. Only the installs that set up Rayfish as administrator give them
(`install.sh --with-rayfish`, `install.ps1 -WithRayfish`, or the Mac app's Rayfish setup, which asks
for your password); otherwise run `sudo ray set-operator $USER`, or on Windows
`ray set-operator <user>` in an Administrator PowerShell ([docs/lan-access.md](docs/lan-access.md)
§4, "The system info port rule"). A device shows the plain computer icon and no `System:` line
when it runs no Nestwork engine or an older one, when its engine could not add the rule (no operator
rights, or a deny rule for the port), when either machine is on standby, when a firewall on that
device blocks the port, or after any error; Nestwork never guesses it from a name. A device whose
engine reports another OS shows the plain computer too, with `System: Other`. While a device stays
connected without an answer, Nestwork asks it again every 5 minutes, so after its engine adds the
rule or you fix its firewall the OS shows within at most 5 minutes (or as soon as it connects
again, at most once a minute).

The word is what the program listening on that device's port 47318 says: Nestwork shows it as
given and does not check it (another program on that device that took the port first could say
anything).

- macOS: if you turned on the application firewall, macOS may ask once whether the Nestwork engine
  may accept incoming connections. Allow it, or other devices see no OS for this Mac.
- Windows: Windows Firewall must let port 47318 in too: the installer's `Nestwork-Mesh-In` rule
  does ([docs/lan-access.md, §6 Windows](docs/lan-access.md#windows)); without it, other devices
  see no OS for this PC. The engine listens on this PC's mesh addresses at every start, so Windows
  Firewall may ask once whether to allow `nestwork-app.exe` (or `nestwork.exe` for `nestwork daemon`).
  Allow it. If you chose Cancel or Block, Windows may keep a block rule for the program: other
  devices then see no OS for this PC, and the IPv4 bridge stops too. To fix it, delete that block
  rule ([docs/lan-access.md, §6 Windows](docs/lan-access.md#windows), the paragraph on block
  rules).

## Your device's name

A device that joins a network with no name given takes its own name, folded to what Rayfish
allows: a Mac named `Laptop-Pro` becomes `laptop-pro`. A device that has no usable name of its
own (phones report `localhost` or `android`), or whose name another device on the network already
has, gets a random word instead. `Add a device` and `nestwork join` send no name unless you type
one.

To change this device's name, select `This Mac` / `This PC` in the Nestwork window and click
**Rename** (next to **Copy name**), or run `nestwork rename <name>` (`--network <network>` for one
network; all networks by default). Type it as you like (`Laptop Pro`, `my_laptop`): Nestwork
keeps letters a-z, digits and `-`, turns spaces, `_` and `.` into `-`, drops other characters
(also accented letters: `École` becomes `cole`) and cuts it to 63 characters; the window shows
the result under the field (`Saved as laptop-pro`) when it differs. `localhost`, `unknown` and
`android` cannot be used: Rayfish keeps them for devices without a name. The new name also changes
this device's address `<name>.<network>.ray` on each network, so other devices reach it under the
new name, and the old one stops working. On a network this device coordinates, a name another
device already has gets a number (`laptop-1`); on the others the coordinator may still change it,
and the window shows the name Rayfish reports. A network Rayfish is still starting (just after a
restart) keeps its old name; Nestwork says so, and you rename again a minute later. Renaming
needs Rayfish operator rights, like sending files. Only this device can be renamed here; another device renames itself.

## More coordinators

A coordinator holds its network's key: it can add devices (invites, join requests) and remove
them. The device that created a network is its first coordinator. Make another device a
coordinator too, a phone included, so the network keeps working when the first one is off: in the
Nestwork window select the device and click **Make coordinator** (a key icon; `Make coordinator
of <network>` when you share several networks with it), then confirm. Or run:

```
nestwork coordinator add <network> <device>      # give <device> the key of <network>
nestwork coordinator list [<network>]            # every coordinator Rayfish lists
nestwork coordinator cancel <network> <device>   # drop a grant still waiting for <device>
```

A device that is offline gets the key when it next comes online (a phone: when Rayfish is active
on it), **while this machine is on too**: the grant waits in this machine's Rayfish, and only it
delivers it. Until then the window shows `Waiting for <device> to come online (keep this Mac on)`
(`this PC` on Windows) with **Cancel**. The confirm dialog and the CLI name the device by its name on that network and
its short id (`laptop-1 (1a2b3c4d5e)`), so a look-alike name shows as such. Only a
coordinator of the network can do this, and it needs Rayfish operator rights, like sending files.
**This cannot be undone**: Rayfish has no way to take the key back, and a coordinator cannot be
removed from the network; only the device itself can leave. Coordinators show `Coordinator` in
the window's list and on their page. `nestwork coordinator list` shows them all; the ones this
machine made wait there as `waiting until it is online` until they have the key (without operator
rights it shows the coordinators only, and says so).

## Install

macOS and Linux, for your user (no sudo):

```sh
curl -fsSL https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.sh | sh
```

Windows x64, for your user (no administrator rights), in a normal PowerShell window:

```powershell
irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1 | iex
```

macOS gets `Nestwork.app` and the `nestwork` command (`~/.local/bin`); Linux gets the `nestwork`
command and engine; Windows gets `nestwork.exe` (command and engine, no app yet) in
`%LOCALAPPDATA%\Programs\Nestwork`, added to your user `PATH`. Pinning a version, upgrade,
uninstall, verifying downloads and installing Rayfish (`--with-rayfish`, `-WithRayfish`):
[docs/install.md](docs/install.md).

From source, with Rust (the version in `rust-toolchain.toml`):

```sh
cargo build --release -p nest-cli     # target/release/nestwork
scripts/bundle-app.sh                 # macOS only: target/bundle/Nestwork.app
```

## Development

```sh
scripts/check.sh   # unsafe guard, fmt, clippy -D warnings, all tests
```

Contributor rules are in [AGENTS.md](AGENTS.md) and [REVIEW.md](REVIEW.md); changes are listed in
[CHANGELOG.md](CHANGELOG.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.
