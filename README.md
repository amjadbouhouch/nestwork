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
`ray files` lists, accepts and rejects: the file is offered to the other machine and waits there
until someone on it accepts or rejects it, unless that machine accepts files from yours on its own
(`ray files auto-accept`, or Rayfish's auto-accept for your own devices on a network): then
Rayfish saves it there at once.

```sh
nestwork send laptop report.pdf photo.jpg   # offer files to `laptop` (queued if it is offline)
nestwork files                              # what waits for you, what is queued, what is moving
nestwork files accept 3                     # save file 3 into your Downloads folder
nestwork files reject 4                     # drop file 4 without fetching it
```

In the app window (macOS, Windows), drop files on the window, select a device and click
**Send to …**; the **Files** page lists what waits for you with **Accept** and **Reject**, and the
menu shows `N files waiting…` when files wait. Accepted files go into your `Downloads` folder
(`<home>/Downloads`; on Windows a Downloads folder moved elsewhere is not followed). When Rayfish
has saved the file within 30 s, the window and `nestwork files accept` show the path Rayfish
reports (control characters shown as `?`, cut after 400 characters); a larger file is still being
received then, and they name the folder instead (the transfer list shows the path when it is
done). Received files are never opened or run by Nestwork. Rayfish marks no received file as
downloaded (no macOS quarantine flag, no Windows Mark of the Web), so a program you open from
Downloads gets no Gatekeeper or SmartScreen warning: accept files only from people you trust.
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
