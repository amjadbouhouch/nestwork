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
- Windows: Nestwork's home, `run/` and secret files (identity key, approvals, known peers) get
  their own permissions when created: only you and the system can open them, and they no longer
  inherit from your profile folder. Nestwork refuses any of them that others can open, or that
  another account owns, and prints the `icacls` command that fixes it. For a folder that command
  also fixes what is inside, so one command repairs a home made by an earlier Windows build. A
  file inside that grants access to another account directly is named on the next run with its
  own command. Taking back a file or folder another account owns (for example one made from a
  terminal run as Administrator) needs a terminal opened as Administrator; or move it away and
  Nestwork makes a new one (for the home or the identity key: a new identity that every peer
  must approve again).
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
- macOS app: the setup opens the network it creates or joins, so the machines on it reach every
  service on this Mac that listens on the network, as on a home Wi-Fi; services that listen only
  on 127.0.0.1 stay private. The done screen says so, and how to close it again. It opens
  nothing, and says why with the `nestwork open <network>` command, when a deny rule in this Mac's
  Rayfish firewall would no longer apply to machines on that network, or when the join still waits
  for a coordinator. If opening fails, the network stays and the done screen gives the reason.
  Networks this Mac was on before are not opened: on a Mac already on a network the setup skips
  that step. Choosing the name "any" for a new network again says to choose another name.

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
