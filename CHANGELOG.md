# Changelog

All notable changes to Nestwork are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Windows: `nestwork` talks to the Rayfish service (status, peers, ping, invites, joins and the
  other network changes). It only opens Rayfish's own pipe, and refuses it unless the pipe was
  created by the Rayfish service; a user who is not the Rayfish operator is told to run
  `ray set-operator` from a terminal opened as Administrator.
- Windows: the Nestwork engine runs (`nestwork daemon`), and `nestwork engine status`, `pending`,
  `approve`, `deny`, `revoke` and `machines` talk to it. Only your own Windows account can reach
  it: its control pipe has a random name, admits only you (and SYSTEM), refuses network clients,
  and the commands check that the pipe really belongs to your engine (it must send a secret from
  your private run directory) before sending anything; no pipe server can act as you.
  Clipboard and services with other machines are not on Windows yet.
- Windows terminal and clipboard: in `nestwork shell`, arrows, Home/End, function keys, Ctrl and
  Alt keys and any Unicode text reach the remote shell as a Unix terminal sends them, window
  resizes follow, Ctrl-C goes to the remote program and `~.` disconnects; Ctrl-Break and closing
  the console window end `shell`, `exec` and `forward` cleanly (Windows does not tell nestwork
  about logoff or shutdown). Use Windows Terminal or the classic console for `shell`; Git Bash's
  own window (mintty) may not pass key presses to it. Copies a password manager marks private are
  not synced, and text Nestwork puts on the clipboard (received clipboard text) stays out of
  Windows clipboard history, cloud sync and clipboard monitors.
- `nestwork open [<network>]` lets the machines on a network reach every service on this machine
  that listens on the network, as on a home Wi-Fi: every port and protocol, also for machines that
  join the network later. Services that listen only on 127.0.0.1 stay private. Each time a network
  is opened, Nestwork says this in plain words (on Windows also that Windows file sharing and
  Remote Desktop, if turned on, are reachable). If a deny rule applies to some of the network's
  machines today, `open` lists it and changes nothing unless given `--override-deny`. Opening a
  network that is already open says so and sends nothing.
- `nestwork close [<network>]` removes that rule again, also for a network this machine has left,
  then lists what still lets that network's machines in (port shares, rules a network suggested,
  rules for every network or for another network they share, an inbound default of allow, the
  Rayfish firewall being off). It exits 1 when anything but pings and mesh SSH still lets them in,
  or when it could not finish. Both commands need the network name only when this machine is on
  several networks.
- `nestwork join` opens the network it joined, as `open` does. If it cannot, it prints that the
  machine joined, why the network was not opened and the command to retry, and exits 1. A join
  that waits for a coordinator opens nothing and says how to open the network later.
  `nestwork invite create` opens the network too, once the invite is created; if it cannot, the
  invite still stands, a note says why, and the exit code is 0.
- Core for opening a network to your machines (used by `open`, `close`, `join` and
  `invite create`): one Rayfish rule per network lets the machines on it reach every service
  here, as on a home network. Before adding it, Nestwork reads the firewall once; if an inbound
  deny rule applies to a machine on that network today (on the network, on every network, or on
  another network one of its machines also shares with this one), it adds nothing unless asked
  to. A deny rule added after that read, or one on a network that a machine joining later shares,
  is not seen. When asked to go ahead, a deny rule on that same network for every protocol, with
  no port and no peer given, is deleted by Rayfish (it has the new rule's selector), and closing
  does not bring it back, but one the network suggested comes back when Rayfish next applies that
  network's suggestions (after the new rule, or waiting for review again); other deny rules stay,
  after the new rule. Closing removes only rules of exactly the shape Nestwork adds, also for a
  network this machine has left.

### Changed
- `nestwork share <port>` on a network opened on every port by a rule (the one `open` adds, one
  the network suggested, or one for every network) says so and changes nothing, unless a deny rule
  before that rule covers the port. `nestwork unshare <port>` names `nestwork close` when the rule
  `open` adds still lets the port in.
- Owner decision (2026-12-08): the command list fixed by slice S0 gains `open` and `close`.

### Upgrading
- Networks joined or created with v0.1.0 stay as they were: nothing opens by itself. Run
  `nestwork open <network>` for each network whose machines should reach every service here.

## [0.1.0] - 2026-12-07

### Added
- `nestwork` command-line tool (macOS and Linux): show your Rayfish networks and peers, create and
  accept invites, and manage who may log in over mesh SSH.
- Remote access to your own machines: list folders and read files on a peer, run a command, or
  open an interactive shell; SSH host keys are pinned on first use.
- Clipboard between machines (on demand, optional automatic sync) and port sharing: list a
  machine's services, open a local port to your networks, forward a peer's port to this machine.
- Nestwork engine (`nestwork daemon`): connects to other engines, and only engines you approved
  may use this machine's clipboard and services (`pending`, `approve`, `deny`, `revoke`).
- macOS menu bar app: installs or starts Rayfish with one password prompt, creates or joins a
  network, shows your devices, and keeps the engine running at login.
- `nestwork exec` to Windows peers: the command is quoted for Windows PowerShell, so arguments
  arrive unchanged and the program's exit code comes back; arguments PowerShell 5.1 cannot pass
  (empty, with `"`) are refused ([docs/exec-windows.md](https://github.com/amjadbouhouch/nestwork/blob/v0.1.0/docs/exec-windows.md)).
- Release archives for macOS (Apple silicon, Intel: `Nestwork.app` and `nestwork`) and Linux
  (x86_64, aarch64: static `nestwork`), with `SHA256SUMS`, GitHub build attestations and
  third-party license notices.
- `install.sh` for macOS and Linux (`curl -fsSL …/install.sh | sh`): installs one pinned release
  per user without sudo, checks every download against the SHA-256 built into it, upgrades and
  downgrades in place, uninstalls (`--uninstall`, `--purge`); `--with-rayfish` installs Rayfish on
  macOS with one sudo prompt and prints the pinned steps on Linux
  ([docs/install.md](https://github.com/amjadbouhouch/nestwork/blob/v0.1.0/docs/install.md)).
