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
- Core for opening a network to your machines (no command uses it yet): one Rayfish rule per
  network lets the machines on it reach every service here, as on a home network. Before adding
  it, Nestwork reads the firewall once; if an inbound deny rule applies to a machine on that
  network today (on the network, on every network, or on another network one of its machines
  also shares with this one), it adds nothing unless asked to. A deny rule added after that read,
  or one on a network that a machine joining later shares, is not seen. When asked to go ahead,
  a deny rule on that same network for every protocol, with no port and no peer given, is deleted
  by Rayfish (it has the new rule's selector), and closing does not bring it back; other deny
  rules stay, after the new rule. Closing removes only rules of exactly the shape Nestwork adds,
  also for a network this machine has left.
- `nestwork status` has an ACCESS column. It shows what Rayfish's firewall on this machine lets
  in, nothing else: `open` when a rule of this machine for that network lets its machines reach
  every port here, `open (...)` when something else does (a rule for all networks, the firewall
  off, an inbound default of allow, a rule the network suggested), `closed` when they reach only
  the ports you share, unless they are also on an open network with this machine.
  Services that listen only on 127.0.0.1 stay private either way, and the computer's own
  firewall can still block a port. Under the table it names up to three closed networks and gives
  `nestwork open <network>`; a network named `any` is told it must be renamed first
  (`ray network rename`). It also points out an open rule left for a network this machine is not
  on (a new network with that name would be open at once), with `nestwork close <network>`. If
  Rayfish's firewall cannot be read, ACCESS shows `?`, one line gives the reason, these notes are
  left out, and the rest prints as before.
- `nestwork services` shows a port that an open network lets in as `yes (open to "home")`
  (`yes (open to "home", suggested by the network)` when the rule that opens it is one the
  network's coordinator suggested, as `status` shows it), and its hint gives both
  `nestwork share <port>` (one port) and `nestwork open <network>` (every port of a network). An
  allow-all rule for a network this machine has not joined (left over, or still waiting or saved)
  lets no one in now, and `services` does not count it.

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
