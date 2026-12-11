# Changelog

All notable changes to Nestwork are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.7] - 2026-12-11

### Added
- Make another device a coordinator, a phone included (slice C-1): on another device's page in the Nestwork window, **Make coordinator** (a key icon) asks `<device> (<short id>) will be able to add and remove devices on <network>. This cannot be undone.` (the device's name on that network, so a look-alike such as `laptop-1` shows as such; **Make coordinator** / **Cancel**, the focus on **Cancel**, so Enter and Esc cancel) and gives it the network's key with Rayfish's `AdminAdd`. A device that is offline shows `Waiting for <device> (<short id>) to come online (keep this Mac on)` (`this PC` on Windows) with **Cancel** (Rayfish's `AdminCancel`): the grant waits in this machine's Rayfish, which delivers it only while this machine is on too. `Coordinator` shows next to every device that holds the key (this one too) in the list and on its page. The action is there only on networks this machine coordinates, one per network (`Make coordinator of <network>` when there are several; orchestrator decision C-1), and one change runs at a time. New command `nestwork coordinator add|cancel|list` (orchestrator decision C-1 adds it to the command list); `list` shows every key holder Rayfish reports (the roster's coordinators, plus the grants this machine made, waiting ones last, leaving out devices that have left; Rayfish's `AdminList` needs operator rights: without them `list` still shows the roster's coordinators, says the waiting grants could not be read and exits 1). `add` and `cancel` name the device by its name on that network and its short id. `RayAdmin::grant_coordinator`, `cancel_grant` and `coordinators` refuse before any request a device that is unknown or not on that network (exit 1), this machine (exit 2), and a network this machine does not coordinate (new error `NotCoordinator`, exit 1); no operator rights and Rayfish not running give the usual texts (exit 1 / 3). Orchestrator decisions C-1: the device is named to Rayfish by its mesh address on that network (never its name, which another device could copy, nor its id, which Rayfish matches to every device a paired user owns; a device named after that address is refused); a device that already holds the key gets no request (`nothing changed`); a grant waits up to 90 s for Rayfish (which delivers and publishes it within 65 s), then says `not confirmed`; a device that saved the key while Rayfish could not record or publish it (Rayfish's `peer saved the network key, but …` and `could not save the updated roster …`) is reported as holding the key; the CLI's cancel hint carries the words `NETWORK DEVICE`, never names. A grant cannot be undone: Rayfish has no revoke and does not remove a key holder. Two new window commands, `main_make_coordinator` and `main_cancel_coordinator`, granted to the main window only.
- Cancel on a file being received (owner report 2026-12-11, slice F-3): in the window's `Files` page a receive Rayfish lists as moving has **Cancel**, and `nestwork files cancel <id>` (new; also cancels a send) takes it too. Orchestrator decision F-3: Cancel on an incoming file stops it and drops it: Rayfish's `CancelTransfer` on the receive; Rayfish answers at once and, when the receive task ends, marks the transfer failed and puts the offer back in its queue under its old id; Nestwork waits until the transfer is no longer listed moving, reads the lists once more and rejects (`RejectFile`), among the waiting offers from the same sender with the same name and size that were not waiting before the cancel, the one with the lowest id that no other cancel took (offer ids only grow, so a look-alike that arrived meanwhile has a higher one). The row then reads `Canceled`. Through the running engine (new control request `FilesCancel`), which from before the stop until 5 minutes after the cancel ends saves no offer like it on its own (each one it sees waits with `Like a file you canceled`), and never the canceled offer itself; with no engine the app or CLI does the same stop and reject. The canceled offer is written before its reject to `files-canceled.toml` in the Nestwork home (a private file like `files.toml`, links refused, the newest 256 kept) and removed once rejected; the engine reads that list at every check, never saves a listed offer on its own (it must match by Rayfish offer id, sender, name and size: ids survive a Rayfish restart, but a new offer may reuse the id of one gone), rejects it again, and drops the entry once Rayfish no longer lists it; a cancel that did not see its offer again within 10 s writes an entry without an id, which holds offers like it for 5 minutes. If the reject fails, the window says `Canceled <name>, but Nestwork could not reject it: … It waits under Waiting for you.` (`nestwork files cancel` prints the same with `nestwork files reject <offer>`), and while an engine that saves files on its own runs, the file waits under `Waiting for you` with `Canceled; Nestwork could not reject it: …` (after an engine restart `Canceled; Nestwork rejects it again` until its first retry). A receive that finished before Cancel says `It finished before Cancel reached it; it is saved` and nothing is rejected.

### Changed
- A file the engine would save on its own but that waits for one of the two receive slots is no longer a question (owner report 2026-12-11: the third of three photos sat under `WAITING FOR YOU` with **Accept**/**Reject** and no reason): it is `Queued` under `TRANSFERS` with one **Cancel** (which rejects it through the engine, new control request `FilesCancelOffer`: the engine marks it never to be saved on its own and lists it in `files-canceled.toml` before the reject, so a slot freeing at that moment does not start it; `nestwork files reject <id>` on a queued file does the same), is not counted in the `Files` badge or the menu's `N files waiting…`, and is saved when a slot frees. `nestwork files` lists it under `Queued (saved on its own when a receive ends)`. With **Require approval** on nothing changes; files waiting for another reason (`Needs your OK`, not enough space, too many from a sender, standby) stay under `WAITING FOR YOU` with it.
- The `Files` page's Transfers rows canceled from this window read `Canceled` (a send canceled while moving adds `<device> may still get it`), not Rayfish's `failed`. `nestwork files` says how to stop a transfer.

## [0.2.6] - 2026-12-11

### Added
- Rename this device (owner request 2026-12-11, slice R-1): in the Nestwork window, `This Mac` / `This PC` has **Rename** (a pencil icon) next to **Copy name**; the name becomes a field with the name selected, Enter or **Save** saves, Esc or **Cancel** leaves it. Other devices have no Rename (a device renames only itself). New command `nestwork rename <name> [--network <network>]` (orchestrator decision R-1 adds it to the command list), printing `old -> new` per network. Both rename this device on every network it is on (or the one named) with one Rayfish `SetHostname` per network whose name differs (none when it already has the name), which also changes its address `<name>.<network>.ray`; it needs Rayfish operator rights. What is typed is folded first (orchestrator decision R-1): letters lowercased, spaces, `_` and `.` to `-`, other characters dropped (accented letters too: `ÉCOLE` → `cole`), repeated `-` collapsed, no `-` at either end, at most 63 characters; the window shows `Saved as <name>` under the field while typing when the result differs, and greys Save when nothing is left (`nestwork rename` exits 2). Rayfish's placeholder names `localhost`, `unknown` and `android` are refused the same way (orchestrator decision R-1). A network that refuses keeps its old name and the window and the CLI say which and why (the CLI exits 1); so does a saved network Rayfish has not started yet (it gets no request: `Rayfish is still starting it; rename again in a minute`), also when it is the only one. When Rayfish does not answer within 30 s the rename stops: that network's new name is `not confirmed` (Rayfish saves the name before it answers), the networks after it were not tried, and the window shows no `.ray` name for it until Rayfish's reading tells; no operator rights or Rayfish not running stop before any network is renamed, with the usual texts (exit 1 / 3). A name another device already has on a network this device coordinates gets Rayfish's number at once (`laptop-1`), shown as such; on other networks the coordinator may still change it, and the window shows what Rayfish reports. The window shows the new name at once and follows Rayfish's reading within seconds; its `.ray` name follows the usual rule (none while another device on that network has the name). Two new window commands, `main_rename_preview` and `main_rename`, granted to the main window only; they take the typed text only.

### Changed
- `Add a device`: the empty name field for the new device reads `Its device name`: with no name, a joining device takes its own name, folded (`Laptop-Pro` → `laptop-pro`), or a random word when it has none of its own (phones report `localhost` or `android`) or that name is taken on the network (Rayfish's rule). The app's join and `nestwork join` already sent no name unless one is given (checked; unchanged).
- A send canceled while the device was already fetching it now reads `Canceled. <device> may still get it` in the window: Rayfish only drops the sender's copy, so a fetch already running may finish and the device is not told (owner report 2026-12-11: a 25 MB file canceled on `mac` still arrived on `win2`).

## [0.2.5] - 2026-12-10

### Added
- Files arrive like AirDrop (owner decision 2026-12-10, F-2: "By default there is no approval: drag and drop -> sent. Unless the user switches a config like 'Require approval' to on."): the Nestwork engine (the app's and `nestwork daemon`) saves each file a device on your networks sends into your `Downloads` folder as it arrives, unless **Require approval** is on. It reads Rayfish's file lists at most every 3 s (every 15 s while Rayfish does not answer, logged once), saves at most 2 files at once (Rayfish's moving receives count), tries each offer once per engine run (a refusal leaves it waiting with the reason; an engine restart tries again once), never while Rayfish is on standby or its status cannot be read, and not when the free space of the Downloads volume, less what the receives already running may still write, less twice the file's size (Rayfish fetches into its store, then copies), would be below 2 GiB (`Not enough free space`); a sender that stalls keeps its slot until Rayfish gives up on it. Rayfish's own auto-accept is not used. Orchestrator decisions F-2: the engine does it (so it works without the app); the setting is read at every check; a settings file that is not private, is a link or cannot be read is refused and counts as approval on (a corrupt one counts as off, with a log line); the free space Windows reports comes from `GetDiskFreeSpaceExW`, the one call besides DACLs in the existing `identity/winacl.rs` unsafe exception; at most 100 files per sender per hour are saved on their own (empty files count), the rest wait with `Too many files from <device> this hour`; names ending in `.lnk .url .scf .library-ms .searchconnector-ms .desktop .website .appref-ms` (any case, also before trailing dots and spaces) and names with bidirectional control characters (U+202A-202E, U+2066-2069, U+200E, U+200F, U+061C) are never saved on their own and wait with `Needs your OK`.
- **Require approval** (default off), per user in `files.toml` in the Nestwork home (a private file, 0600 / owner-only DACL, links refused): `nestwork files approval on|off` (through the running engine, which checks again at once; saved for the next start when no engine answers), a switch on the window's `Files` page, and its state in `nestwork files` (with why files do not arrive on their own now, when they would otherwise: standby, no engine, an older engine). New control request `FilesApproval` and engine view field `receive` (older engines answer Unsupported; older apps ignore the field).
- Every file Nestwork accepts, on its own or by a click (window or `nestwork files accept`), is marked as downloaded once Rayfish says it is saved: macOS `com.apple.quarantine` (Safari's format, agent `Nestwork`), Windows the `Zone.Identifier` stream with `ZoneId=3`; nothing on Linux; an existing mark is kept. Gap (README): the file is in Downloads unmarked from when Rayfish writes it until the mark; a receive that outlives the accept's wait (the engine's, the app's or `nestwork files accept`) is matched by transfer to what Nestwork accepted and marked by the engine within 3 s of Rayfish listing it done, in the folder that accept named (new control request `FilesWatch`; older engines answer Unsupported and the app and CLI say the file is not marked); a receive Nestwork cannot follow is logged by count, with no name. Files Rayfish saves on its own are not marked. A file that could not be marked shows `Not marked as downloaded` on its `Files` row and in the accept's result. Nestwork never opens or runs a received file.
- The window's `Files` page lists the files received recently (from this engine run, newest first) with **Show in folder**, which selects the file in Finder (`open -R`) or File Explorer (`explorer /select,`) after checking it is a regular file directly in Downloads, never opening it; a waiting file shows why it was not saved on its own; sends from here get **Cancel** (Rayfish's `CancelTransfer`, also for a queued send). The menu shows `Received <name>` for the newest file received in the last hour (opens `Files`).
- `RayAdmin::cancel_transfer` cancels a send from here that Rayfish lists as offered or moving.
- The Nestwork engine (the app's, and `nestwork daemon`) adds one Rayfish firewall rule per network this machine is on, `in allow tcp 47318 any <network>`, so the machines on that network reach the device OS answer (port 47318) and nothing else; before, Rayfish's default deny kept every device's OS blank unless its network was open (orchestrator decision M-R6). It checks at start and once a minute while Rayfish is up (nothing on standby), adds the rule only where it is missing (the same rule suggested by the network counts as there), never on a network named `any`, and never where a deny rule may stop TCP 47318 on that network, on every network, or on another network one of its machines shares with this one (the new rule would go first). A rule removed by hand is added back once; removed again, it is left out until the engine restarts. Adding it needs Rayfish operator rights, which only the installs that set up Rayfish as administrator give (`install.sh --with-rayfish`, `install.ps1 -WithRayfish`, the Mac app's Rayfish setup); otherwise `sudo ray set-operator $USER`. When Rayfish refuses, the engine tries again every 30 minutes; other errors, after 5 minutes. Each of these is logged once per engine start on the engine's stderr (its log), with no network name. Rayfish keeps the rule after `ray leave`, and it stays after the engine stops or Nestwork is uninstalled; after leaving it lets nobody in until this machine is on that network again (docs/lan-access.md §4 and §7 say how to remove it). Windows Firewall is not changed: the `Nestwork-Mesh-In` rule lets the port in; without it a PC shows no OS to other devices.
- `nestwork status` has a line `System info port (TCP 47318): open to "…"; a deny rule closes it on "…"; no rule for "…".` naming the networks whose firewall holds an allow rule for the port (Nestwork's, or the same rule suggested by the network), those where a deny rule keeps the engine from adding one, and those with no rule.
- Android: plan and repo rules for a Nestwork phone app (docs/android-plan.md; orchestrator decision NW-A, user-approved: the app embeds Rayfish's core through `ray-mobile` at the ray-proto tag, in its own Cargo workspace under `android/`, with a Kotlin + Jetpack Compose UI) and its first build: the app starts Rayfish on the phone and shows this device's network and address (A0).

### Changed
- The window sends dropped files at once: on a device row to that device, elsewhere on the `Devices` page to the device shown; on `This Mac` / `This PC`, the `Files` page or `Add a device` the drop is kept with a `Send to` choice (orchestrator decision F-2: the Files and Add pages show no device, so nothing goes out unseen). `SEND FILES` is a drop zone (an upload icon and `Drop files here`); each file has one line (`Sending…`, `Waiting for <device> to accept`, `Queued: <device> is offline`, `Sending 1.0 MiB of 3.0 MiB` with a progress bar, `Sent`, `Canceled`, `Not sent: …` in red) followed from Rayfish's transfer list.
- `nestwork send` and `nestwork files` texts: an offered file is saved there by Nestwork, or waits there until someone accepts it; `nestwork files` ends with the receiving state.
- The app window shows each device's OS as a small monochrome icon before its name in the device list and in its details header: an apple for macOS, four panes for Windows, a penguin for Linux, a plain computer for another OS or no answer (never guessed from a name); screen readers read `macOS`, `Windows`, `Linux`, `Other system` or `Unknown system`. This computer's row has its icon too. The `macOS · ` word before the row's address is gone; `System: …` stays in the details (M-R6).
- `nestwork share 47318` and `nestwork unshare 47318` refuse the port (exit 2, nothing sent): it is Nestwork's own and the engine keeps its rule; `nestwork close` never removes that rule and names it apart as letting in TCP 47318 (Nestwork's system answer), like the mesh SSH note: it does not make `close` exit 1 (M-R6).
- macOS and Windows: the Nestwork window has less text (orchestrator decision M-R7). A device's page shows its name, dot and state word, then **Ping** and **Copy name** buttons with icons; Ping shows one result beside the button (the average round trip, e.g. `9 ms`, with `· N of 5 lost` when probes were lost, `No reply`, or the error) and its probes, chart and summary behind `Ping details`; addresses, link, networks and Rayfish id are in a collapsed `Details` (open or closed for the whole window until it closes). The Ping hint, the waiting line and the hint lines on the `Add a device` page are gone; how an invite is used on the other device moved to an (i) button next to the page's one-line text. The page's invite list (`Unused invites`) shows only invites whose code still works, each with **Revoke**, and is hidden when there are none; used, revoked and expired invites are no longer listed there (`nestwork invite list` still shows them all).

## [0.2.4] - 2026-12-10

### Added
- macOS: Nestwork has a Dock icon, a Cmd-Tab entry and an app menu (About, Hide, Quit Nestwork ⌘Q; Edit with Copy, Paste and Select All; Window) while one of its windows is open, and is menu bar only again when the last one closes; Keep in Dock works, and a click on the Dock icon, or opening Nestwork.app from Finder, Launchpad or Spotlight, opens the Nestwork window. Quit (⌘Q, the app menu, the Dock) quits like the menu's Quit Nestwork: the engine keeps running. On macOS and Windows a start by hand opens the Nestwork window (on Windows only when WebView2 is installed) and a start by Open at login does not (the app LaunchAgent now passes `--autostart`, as the Windows Run value does; the app rewrites an older agent when it starts, and treats a start by that agent as a login start until then); a second start by hand while the app runs asks it to open its window (an empty request file in the private `run/` folder, `run/app.open`, carrying nothing else) instead of only exiting (M-R3; the request file is an orchestrator decision M-R3: no new crate, same user only).
- The app window shows each device's operating system (`macOS`, `Windows`, `Linux` or `Other`) in the device list and as `System: …` in its details, as reported by that device's Nestwork engine (orchestrator decision M-R5): every engine answers one fixed request on its own mesh addresses only (`200::/7`, none on standby), TCP port 47318, to mesh addresses only, with one word and nothing else (at most 4 connections at once, 2 s for the whole exchange); it asks a device when Rayfish shows it connected, and again every 5 minutes while it stays connected without an answer, at most once a minute per device and 2 at a time, never while on standby. The word is what the program on that port says, shown as given and not checked. A device without an answer (no or an older Nestwork, its network not open to this machine, standby, a firewall, any error) shows no OS. `nestwork services` does not list port 47318 on a mesh address. With it, `nestwork daemon` and the app's engine read Rayfish's status every 15 s even while nothing uses them (before: only while used). Windows: the engine now listens on the mesh addresses at every start, so Windows Firewall may ask once to allow it; a block rule left by Cancel/Block also stops the IPv4 bridge (README).
- Windows: the Nestwork engine (in the app and in `nestwork daemon`) passes mesh TCP connections on to programs that listen on IPv4 only (`0.0.0.0`), as Rayfish does on Linux and macOS: TCP ports below 32768 with nothing on `::`, never Rayfish's mesh SSH ports, to the program at this machine's own IPv4 address (not `127.0.0.1`); and, Nestwork's own rules, on open networks only (not on standby), on this machine's mesh address only, not where a program also listens on a specific IPv4 address, and not for a program Windows Firewall blocks on a Private network (the mesh is treated like one); at most 64 ports, 64 connections per port, 32 per peer, 256 in all; `nestwork services` shows such a port as `yes (bridged by Nestwork)`, or why not; `ipv4_bridge = false` under `[services]` in `config.toml` turns it off (lan-access.md §1).
- Send files with Rayfish's file sharing (orchestrator decision F-1: new subcommands `send` and `files`): `nestwork send <machine> <file>…` offers files to a machine (queued while it is offline), `nestwork files` lists what waits for you, what is queued and what is moving, `nestwork files accept <id>` saves a file into your `Downloads` folder and says where Rayfish saved it, `nestwork files reject <id>` drops it; in the macOS and Windows window, files dropped on the window are sent to the selected device with **Send to …**, a `Files` page lists waiting files with **Accept** and **Reject** and transfers with progress, and the menu shows `N files waiting…`; a machine that accepts files from the sender on its own (`ray files auto-accept`) saves them at once, and Rayfish marks no received file as downloaded (no quarantine flag or Mark of the Web) (NW-69).
- Linux: docs/install.md §10 runs the engine as a `systemd --user` service tied to `graphical-session.target`, so it has the desktop session's `DISPLAY` for the clipboard (with `systemctl --user import-environment DISPLAY WAYLAND_DISPLAY` for sessions that do not pass it on); an engine whose clipboard fails while `DISPLAY` and `WAYLAND_DISPLAY` are both unset or empty now says it has no graphical session (NW-64).

### Changed
- macOS and Windows: the Nestwork window's `Add a device` page now holds the whole invite flow (pick one of the networks this computer coordinates, create a single-use invite, the code with **Copy** and **Show QR code**, the invites with **Revoke**); the code is kept only while the page shows the invite part and is dropped when you leave the page, reload it, make a new code, the page switches to the join part, or you close the window; a click on the Dock icon or a second start brings the window to the front on the page it shows (only `Open Nestwork…` in the menu switches it to `Devices`). On no network the page shows the join flow instead (paste a code and join, or create a network). `Add a device…` and `Join a network…` in the menu open this page; the separate `Add a device` and `Join a network` windows are gone (orchestrator decision M-R4).
- macOS and Windows: the Nestwork window's sidebar has the menu's Connected switch: the same `Connected` / `Disconnected` / `Connecting…` / `Disconnecting…` states, greyed when the menu's is, and the menu's `Could not change: …` line under it; it runs the menu's own toggle, so the two always agree and a click while one runs does nothing (M-R4).

### Fixed
- When a received clipboard cannot be set, the receiving engine logs why (its clipboard backend's error, never the text) and tells the sender a fixed reason: the sender's error then says the other machine reports no graphical session, a clipboard held by another program, or a clipboard that did not answer in time, instead of only "the clipboard could not be set on that machine"; the same for `nestwork clip pull` when the other machine cannot read its clipboard. Older engines ignore the reason (NW-63).

## [0.2.3] - 2026-12-09

### Added
- Windows: `install.ps1` installs the tray app too: `nestwork-app.exe` next to `nestwork.exe`, a `Nestwork` Start menu shortcut, Open at login turned on the first time (the app's own Run value; a `Nestwork` value Nestwork did not write is left alone; `-NoAutostart` skips it), and the app started at the end (`-NoStart` skips it); `-Uninstall` removes the shortcut and the Run value when they start this install's app.
- Windows: the Nestwork tray app, `nestwork-app.exe`, is in the Windows zip. Its menu is the macOS menu with `This PC`; the connect switch is a `Nestwork — Connected` check row, and when Rayfish does not answer (or is older) the menu names the installer's `-WithRayfish` instead of a setup window. It starts the Nestwork engine (`nestwork-app.exe --engine`) within 10 s of the engine no longer answering, and while it still does not, again after pauses that grow from 5 s to a minute; the engine writes to `%LOCALAPPDATA%\Nestwork\Logs\engine.log`, and quitting the app leaves it running. `Open at login` writes a `Nestwork` value to your Run key, never changes one it did not write, and points it at the app again when the app moved. When the app finds no WebView2 runtime as it starts, the menu greys the rows that open a window and adds one line saying the runtime is needed. Errors the app cannot show in the menu go to `%LOCALAPPDATA%\Nestwork\Logs\app.log`.
- Windows: the Nestwork window (`Open Nestwork…`, as on macOS) with `This PC` for this computer; `Add a device…` opens it on its `Add a device` page; its Copy buttons put the `.ray` name or IPv6 address on the clipboard as plain text (like the menu's Copy rows, so clipboard history keeps them); without WebView2, `Open Nestwork…` is greyed with the other window rows.
- macOS: a Nestwork window (`Open Nestwork…` in the menu, and at the end of each `All devices (N)` submenu): this Mac and every device grouped by network with a search box, each with the menu's dot and state word; for the selected device its `.ray` names and IPv6 addresses with Copy buttons, the link Rayfish reports, the networks it is on, and a Ping button that asks Rayfish for 5 probes and shows each round trip, a small chart and a summary. It updates from the menu's own live reading. `Add a device…` now opens this window on its `Add a device` page, whose button opens the invite window (or the join window when this Mac is on no network).

## [0.2.2] - 2026-12-09

### Changed
- macOS menu: a switch at the top connects and disconnects this Mac (it replaces the `Connected` row); `This Mac` and each device show their `.ray` name when the name Rayfish reports for them on that network is a valid DNS label that no other machine on that network reports (the rule Rayfish's Magic DNS table uses); devices show a colored dot and `Connected`, `Not connected`, `Checking…` or `Not checked` (an idle device is pinged when the menu opens, at most once a minute and at most four at a time), the link type and round trip in their submenu, and at most three per network, with every device listed under that network (up to 100, then a line says how many more) under `All devices (N)`.

## [0.2.1] - 2026-12-09

### Fixed
- `nestwork join` accepts an invite code piped from Windows PowerShell 5.1, which can put an
  invisible byte order mark (BOM) in front of it; before, the code was refused as "unexpected
  characters". A code redirected from a UTF-16 file (`nestwork join < code.txt` in `cmd`, for a
  file that Windows PowerShell 5.1 wrote with `>`) works too.

## [0.2.0] - 2026-12-08

### Added
- Windows install: `irm https://github.com/amjadbouhouch/nestwork/releases/latest/download/install.ps1 | iex`
  installs `nestwork.exe` for your account, without administrator rights, into
  `%LOCALAPPDATA%\Programs\Nestwork` and adds it to your user PATH. On x64 Windows,
  `-WithRayfish` also installs Rayfish after one Windows administrator prompt, which makes your
  account the one that controls Rayfish (replacing any other) and adds the Windows Firewall rule
  `Nestwork-Mesh-In`. When there is no prompt (Rayfish already set up, or no `-WithRayfish`), the
  installer prints the rule's script to run once as Administrator, unless the rule is there. `-Uninstall` removes Nestwork again (and prints the rule's removal); `-Purge` with it also deletes your Nestwork data after asking (`-Yes`
  skips the question).
  Releases now include `nestwork-vX.Y.Z-windows-x86_64.zip` (docs/install.md section 9).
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
- `nestwork open [<network>]` lets the machines on a network reach every service on this machine
  that listens on the network, as on a home Wi-Fi: every port and protocol, also for machines that
  join the network later. Services that listen only on 127.0.0.1 stay private. Each time a network
  is opened, Nestwork says this in plain words (on Windows also that Windows file sharing and
  Remote Desktop, if turned on, are reachable, and ask for a password unless that was turned off).
  If a deny rule applies to some of the network's machines today, `open` lists it and changes
  nothing unless given `--override-deny`. Only a rule this machine added (the one `open` adds, or
  an allow-all for every network) counts as already open: then `open` says so and sends nothing.
  A network open only because the network suggested it, because the inbound default is allow, or
  because the Rayfish firewall is off gets the rule all the same (with the same deny check), and
  `open` says what let the machines in before and that the rule keeps the network open if that
  changes. A network's own suggestion to let every machine in has the same shape as that rule, so
  Rayfish replaces it: `open` says the suggestion is gone, that `nestwork close` does not bring it
  back, and that it comes back if the network sends it again (at the end of the list when this
  machine accepts that network's suggestions automatically, else waiting for review).
- `nestwork close [<network>]` removes that rule again, also for a network this machine has left,
  then lists what still lets that network's machines in (port shares, rules a network suggested,
  rules for every network or for another network they share, an inbound default of allow, the
  Rayfish firewall being off). It exits 1 when anything but pings and mesh SSH still lets them in,
  or when it could not finish. Mesh SSH is the rule `ray firewall ssh on` adds, known by its
  shape, not by the name "ssh" (a network may be called that). Both commands need the network
  name only when this machine is on several networks.
- `nestwork join` opens the network it joined, as `open` does. If it cannot, it prints that the
  machine joined and why the network was not opened, and exits 3 when the Rayfish daemon stopped
  answering, else 1. The command to retry is shown only when a retry can help; for a network name
  Nestwork cannot open, it shows how to rename the network on this machine first. A join that
  waits for a coordinator opens nothing and says how to open the network later.
  `nestwork invite create` opens the network too, once the invite is created. If it cannot (a deny
  rule, no operator rights, Rayfish not answering), the invite still stands and is printed, a note
  on standard error says why the network was not opened, and the exit code is 0.
- Core for opening a network to your machines (used by `open`, `close`, `join` and
  `invite create`): one Rayfish rule per network lets the machines on it reach every service
  here, as on a home network. Before adding it, Nestwork reads the firewall once. Only a rule this
  machine added (that one, or an allow-all for every network) counts as already open, and then
  nothing is sent; a network open only by its own suggestion, an inbound default of allow or a
  firewall that is off gets the rule, and the check below, too. If an inbound
  deny rule applies to a machine on that network today (on the network, on every network, or on
  another network one of its machines also shares with this one), it adds nothing unless asked
  to. A deny rule added after that read, or one on a network that a machine joining later shares,
  is not seen. Every rule with the new rule's selector (that network, every protocol, no port and
  no peer given) is deleted by Rayfish, and each is reported except an older copy of the same
  rule: an allow rule the network suggested is replaced at once, a deny rule only when asked to go
  ahead. Closing brings none of
  them back, but one the network suggested comes back when Rayfish next applies that network's
  suggestions (after the new rule, or waiting for review again); other deny rules stay, after the
  new rule. Closing removes only rules of exactly the shape Nestwork adds, also for a
  network this machine has left.
- `nestwork status` has an ACCESS column. It shows what Rayfish's firewall on this machine lets
  in, nothing else: `open` when a rule of this machine for that network lets its machines reach
  every port here, `open (...)` when something else does (a rule for all networks, the firewall
  off, an inbound default of allow, a rule the network suggested), `closed` when they reach only
  the ports you share, unless they are also on an open network with this machine.
  Services that listen only on 127.0.0.1 stay private either way, and the computer's own
  firewall can still block a port. Under the table it names up to three closed networks and gives
  `nestwork open <network>`; a network named `any` is told it must be renamed first
  (`ray rename`). It also points out an open rule left for a network this machine is not
  on (a new network with that name would be open at once), with `nestwork close <network>`. If
  Rayfish's firewall cannot be read, ACCESS shows `?`, one line gives the reason, these notes are
  left out, and the rest prints as before.
- `nestwork services` shows a port that an open network lets in as `yes (open to "home")`
  (`yes (open to "home", suggested by the network)` when the rule that opens it is one the
  network's coordinator suggested, as `status` shows it), and its hint gives both
  `nestwork share <port>` (one port) and `nestwork open <network>` (every port of a network). An
  allow-all rule for a network this machine has not joined (left over, or still waiting or saved)
  lets no one in now, and `services` does not count it.
- Windows and Linux: after `open` opens a network, after `join` and `invite create` when the
  network is open at the end, and in `status` when this machine is on a network, Nestwork checks
  (read only, never as administrator) whether this computer's own firewall may still stop your
  machines. Windows: when Windows Firewall is on for public networks (Windows usually counts
  Rayfish's network as public) and its `Nestwork-Mesh-In` rule is missing or off, it prints a
  fixed script to run once in PowerShell as Administrator, which adds that one rule (inbound,
  mesh addresses `200::/7` only). Linux: when ufw or firewalld is active, it prints the command
  that lets in Rayfish's interface. If the check cannot tell, nothing is shown. Nestwork never
  changes the firewall itself; macOS is not checked.
- macOS app: the setup opens the network it creates or joins, so the machines on it reach every
  service on this Mac that listens on the network, as on a home Wi-Fi; services that listen only
  on 127.0.0.1 stay private. The done screen says so, and how to close it again; when a rule the
  network suggested or another Rayfish setting already let them in, it says that too. It opens
  nothing, and says why with the `nestwork open <network>` command, when a deny rule in this Mac's
  Rayfish firewall would no longer apply to machines on that network, or when the join still waits
  for a coordinator. If opening fails, the network stays and the done screen gives the reason.
  Networks this Mac was on before are not opened: on a Mac already on a network the setup skips
  that step. Choosing the name "any" for a new network again says to choose another name.

### Changed
- `nestwork share <port>` on a network opened on every port by a rule this machine added (the one
  `open` adds, or an allow-all for every network) says the port is already open to those machines
  (all machines on the network, or the `--peer` machine) and changes nothing, unless a deny rule
  before that rule may cover the port for one of them. A network open only by its own suggestion,
  an inbound default of allow or a firewall that is off still gets the share, so it stays when
  that changes. `nestwork unshare <port>` names `nestwork close` when the rule `open` adds still
  lets the port in, and lists an allow rule whose port Nestwork cannot read as one that may still
  let it in.
- Orchestrator decision (2026-12-08; the owner left this choice open): the subcommand list fixed
  by slice S0 gains `open` and `close`.
- `nestwork services` shows MESH `no (IPv4 only)`, with one line on how to fix it (also listen on
  `::`, IPv6), for a TCP port that listens on `0.0.0.0` with no `::` or mesh-address listener
  beside it, when Rayfish does not pass it on to the mesh: always on Windows, and on Linux and
  macOS from port 32768 up (below 32768 it reads as before; Rayfish's v4bridge passes those on
  when it runs). `nestwork share <port>` adds a note for such a port.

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
