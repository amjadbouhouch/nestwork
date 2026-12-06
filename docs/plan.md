# Private Mesh Network + Desktop App — Brainstorm

> **Goal:** connect my own machines (macOS / Linux / Windows) into a private network **without third-party services and without depending on any one server** — no cloud VPS, no mini PC, no Raspberry Pi, no router acting as hub, no single machine that must stay on. If one or two machines are shut down, the remaining ones must still reach each other.
> On top of that network: **one minimal desktop app** to copy/paste between machines, browse and open files, and open a terminal on another machine.
>
> **Status:** brainstorming — nothing tested yet. The Rayfish test guide is written but not yet run; the first version (headless: engine + command line, no window) is planned (§9).
> **Revised 2026-12-07:** corrected against Rayfish v0.5.21's source and the test guide — port sharing (`--expose` is Linux-only; firewall rule or SSH tunnel instead), firewall closed by default, `ray-proto` has no events (the app polls), the extra "operator" admin step, mesh SSH off by default, SFTP needs the system's `sftp-server` (Windows: optional feature), SSH host keys still checked, Windows admin logins, russh's new home. Recorded my **coordinator decision (option A)**: two trusted coordinators, everyone else a removable member. Marked answered questions in §10. Also recorded the build defaults chosen for the first (headless) version, which I can still change: clipboard on demand first (automatic optional), file tree = whole account, Mac and Linux first (Windows later).
> Revised 2026-12-06 (several times that day): added the desktop app; decided on "one bundled app"; added the app design (what I do vs what the app does, two-part app, modules and languages); wrote a step-by-step EdgeVPN test ([`edgevpn-test-guide.md`](edgevpn-test-guide.md)); **then made Rayfish the leading candidate for the network part** (checked in its source code, v0.5.21) with EdgeVPN as backup. Previous revision 2026-12-05 (two research-council rounds: Claude Fable 5.2 + GPT-6.2 Astra). Earlier versions: `private-mesh-network-brainstorm.backup-*.md`.

---

## 0. In plain words

- I install **one app** on every machine.
- Inside it, a **private network** links my machines directly to each other. No machine must stay on.
- Every machine gets a **private address and a name** (e.g. `desktop.home.ray`), so any program can reach things running on another machine — a web app, a database, SSH — once I share that port (every port starts closed, §3.4).
- The app's **window** lets me:
  - copy on one machine and paste on another,
  - browse another machine's folders in a sidebar,
  - open Markdown and code files with colors,
  - open a terminal on another machine,
  - press ⌘K to search everything.
- **The app does the complex parts.** One installer per system (Windows, Mac, Linux), same app. I double-click, type my admin password once, and paste an invite code. Everything else is automatic (§2.1).
- **Leading candidate for the network part: Rayfish** — free, exists today, with single-use invites, removal of one machine (plain members only — §4.1), a built-in terminal over the network, a signed Mac app and a Windows installer. **Backup: EdgeVPN.** Both must be tested first (§9).
- **Coordinators (decided 2026-12-07, option A):** two machines I fully trust are "coordinators" — they hold the network's key and let new machines in. All other machines are plain members and can be removed. A coordinator can never be removed: if one is lost or stolen, I reset and create a fresh network (§4.1).
- **Languages follow the network part:** with Rayfish → **Rust** (app engine) + **TypeScript** (screens), using Tauri. With EdgeVPN → **Go** + **TypeScript**, using Wails (§2.3–2.4).
- **The big decision:** when two machines can't connect directly (phone hotspots, strict Wi-Fi), Rayfish passes the traffic — still encrypted — through **relay servers run by a company (n0)**. That makes hotspots work, but it's a third party. EdgeVPN has no relays, so those networks simply fail. (§4.1, §10)

---

## 1. What I want

### 1.1 The network
- No server, no hub, no third-party company or account.
- Machines that stay on keep reaching each other when others are switched off.
- No port forwarding or router settings; works behind carrier NAT (CGNAT).
- Keeps working when machines move (home, coffee shop, travel) — machines are found by key, not by address.
- One private address per machine, so **any program** works: web APIs and databases by port, SSH, etc.

### 1.2 The desktop app
| Feature | Decision |
|---|---|
| Runs on | Windows, macOS, Linux |
| Packaging | **One single app** with the network built in — no separate VPN to install |
| Copy/paste between machines | Yes. On demand first; automatic as an option (§3.3) |
| Browse files | Sidebar file tree for each machine |
| Open files | Markdown shown formatted; code shown with syntax colors. View first |
| Edit files | **Nice to have → version 2** |
| Terminal on another machine | Yes — **every machine allows it** |
| Reach services by port | Yes (web API, database…) — this is why the network layer is required |
| Style | Minimal. ⌘K command palette (Ctrl+K on Windows/Linux). Sidebar that hides with a shortcut |

---

## 2. Architecture: one bundled app on every machine

```
          ┌────────── public lookup (DHT) — "phone book" ──────────┐
          │  machines find each other by key; carries no traffic    │
          └─────────────────────────────────────────────────────────┘
                           ▲ lookup only (outbound)
      ┌────────────────────┼───────────────────────┐
 ┌──────────┐        ┌──────────┐            ┌──────────┐
 │  laptop  │◄══════►│ desktop  │◄══════════►│  Win PC  │
 │ the app  │        │ the app  │            │ the app  │
 └────▲─────┘        └──────────┘            └────▲─────┘
      ╚════════════════════════════════════════════╝
   ═══ direct, encrypted link between each pair · every machine equal
   ┄┄┄ Rayfish only: if a direct link is impossible, traffic goes
       through an encrypted relay (default: run by n0) — §4.1
```

### 2.1 What I do vs what the app does

| I do | The app does by itself |
|---|---|
| Download the installer for that machine's system and double-click it | Installs every part, starts automatically, updates itself later |
| Type my admin password **once** per machine | Sets up the private network card and firewall settings. Also makes my user Rayfish's **"operator"** (`sudo ray set-operator <me>`; on Linux `sudo ray up` does it by itself; the Mac app instead trusts the user who connected it) — without this the app can't make invites, allow the terminal or open ports. Turns on Rayfish's terminal (off by default: `ray ssh on`) and allows my machines in, network by network |
| First machine: click **"Create my network"**. Each new machine: paste a short **invite code** shown on one of my two coordinator machines (§4.1) | Creates the keys, gives each machine a private address and a name, finds the other machines, reconnects after sleep or Wi-Fi changes |

**One installer per system:** one file for Windows, one for Mac, one for Linux — all built from the same code. (One single file for all three is impossible: each system has its own install format.) Each is a single double-click that installs everything.

**What the app can't hide:**
- The admin password at install — every system requires it to add a network card.
- "Unknown developer" warnings on Mac and Windows, unless the app is paid-signed (Apple: $99/year). On my own machines I can click past them.
- Networks that block direct connections (phone hotspots, strict Wi-Fi). With Rayfish's relays these may still work; without relays the app can only say so in plain words.

### 2.2 Inside the app: two parts, one installer

```
One installer puts this on each machine:

┌─ APP — runs as me, starts at login, icon in menu bar / tray ──┐
│  Window ......... TypeScript   what I see                      │
│  App engine ..... Rust*        file tree · terminal ·          │
│                                clipboard · ports               │
└────────────────────────────────────────────────────────────────┘
┌─ NETWORK SERVICE — runs as admin, starts when the machine boots ┐
│  Rayfish*  ...... private network, names, firewall,             │
│                   built-in SSH (terminal); files (SFTP)         │
│                   run by the system's own sftp-server           │
└─────────────────────────────────────────────────────────────────┘
  * With the backup (EdgeVPN): network service = EdgeVPN (Go),
    app engine = Go, and the app does terminal + files itself.
```

- **Why two parts:** the clipboard and the terminal must belong to *me*, not to the admin account. A background admin service can't reach my clipboard, and a terminal running as admin would be dangerous.
- **Network service:** the only part with admin rights. Starts at boot, like Dropbox or antivirus.
- **App:** runs as me, starts at login, lives as an icon in the menu bar (Mac) / tray (Windows, Linux). Closing the window doesn't stop it.
- **With Rayfish, much less to build:**
  - **Terminal** = Rayfish's built-in SSH (the standard way to open a terminal on another machine). No passwords or keys to set up for logging in; it opens as a normal user account, not admin — unless the access rule names an admin account (§6). The app still remembers each machine's SSH "fingerprint" (host key) and refuses to connect if it changes.
  - **File tree** = SFTP, SSH's file-browsing twin. Rayfish runs the system's own `sftp-server` program: Mac and Linux have it; **Windows only if the optional "OpenSSH Server" feature is installed**.
  - **Ports** = Rayfish's firewall (every incoming port is closed until opened) + the IPv4 bridge on Mac/Linux, or an SSH tunnel for "this machine only" services (§3.4).
  - My app is then mostly **the window + a small clipboard helper**, talking to Rayfish through Rayfish's own "remote control" protocol (`ray-proto`, made for frontends like this). It sends no live updates (no events), so the app asks Rayfish again every few seconds ("polling") for the machines list and who is online. We take `ray-proto` straight from Rayfish's code at a fixed release tag; the copy on crates.io is months old.
- **What that means in practice:**
  - Screen locked → everything works.
  - Machine just restarted, nobody logged in → the network is up, but clipboard (and anything my app does itself) waits until I log in once.
  - Sleeping or switched off → unreachable.

### 2.3 Modules and languages

Every module has ready-made, maintained building blocks (checked 2026-12-06). Nothing needs inventing.

**First version is headless:** the Rust app engine plus a `nestwork` command-line tool, no window yet. The window and app shell come after it ([`headless-core-plan.md`](headless-core-plan.md), §9).

**With Rayfish (leading) — Rust + TypeScript:**

| Module | What it does | Language | Ready-made pieces |
|---|---|---|---|
| Network service | Private network, names, firewall, built-in SSH/SFTP | Rust — **used as-is, not modified** | Rayfish (bundled) |
| Talking to Rayfish | Status, machines list (asked again every few seconds — no events), invites, firewall rules for port sharing | **Rust** | `ray-proto` (Rayfish's own protocol for frontends; taken from Rayfish's code at a fixed tag, not the old crates.io copy) |
| App engine | Terminal + file tree over SSH/SFTP, clipboard, list of running services | **Rust** | russh (SSH — the same library Rayfish uses) · russh-sftp (files) · arboard (clipboard, by 1Password) · listeners (finds services on ports) |
| Window | Sidebar, file tree, viewer, terminal screen, ⌘K | **TypeScript + React** | xterm.js (terminal screen) · Shiki (code colors) · react-markdown (Markdown) · cmdk (⌘K box) |
| App shell | One desktop app: tray icon, auto-update, single instance | **Rust** | Tauri v2 (mature; tray, updater and single-instance plugins) |
| Installers | One per system | Settings, little code | Tauri bundler: Windows MSI/NSIS, Mac DMG, Linux AppImage/deb/rpm — plus a step that installs Rayfish's service |

**With EdgeVPN (backup) — Go + TypeScript:**

| Module | Language | Ready-made pieces |
|---|---|---|
| Network engine + service | **Go** | EdgeVPN ("use as a library" guide) · kardianos/service |
| App engine (does terminal + files itself) | **Go** | go-pty (terminals) · golang-design/clipboard · gopsutil (ports) |
| Window | **TypeScript + React** | same as above |
| App shell + installers | **Go** | Wails v3 (stable since 2026-10-26) |

### 2.4 Why these languages — and why not the others

- **The language follows the network engine,** so the app can talk to it directly with no glue.
- **Only two languages either way** → simpler for AI coding tools and for any developer hired later.
- **With Rayfish:** we don't change Rayfish itself, so our Rust is only the app engine — a small part. Rust is harder for people than Go, but AI coding tools handle it well, and its strict checks catch many mistakes before the app runs. Tauri is more mature than Wails v3, and Rayfish's own protocol was made with a Tauri frontend in mind.
- **TypeScript + React for the screens** → the most common way to build screens; every piece needed exists.
- **First version = Rust only:** the headless engine and the `nestwork` command line. TypeScript arrives with the window.

| Alternative | Why not (for now) |
|---|---|
| **Wails** (Go) | Right choice only with EdgeVPN. Young (v3 stable since October 2026). |
| **Electron** (JavaScript) | Heavy. Right choice only for Option C (own HyperDHT agent, which is JavaScript). |
| **Separate native app per system** (Swift, C#…) | Three apps to build and maintain. No. |

### 2.5 One installer with Rayfish inside — to check
- **Windows (later — Mac and Linux first):** our installer runs Rayfish's installer inside it. Check: install only Rayfish's service, so there aren't two tray icons.
- **Mac:** Rayfish's polished Mac app is tied to its developer's Apple account (Apple's special network permission). Options: bundle Rayfish's background version (a standard admin service), or pay Apple $99/year and build the network part into our own signed app. (With the background version, the "operator" step of §2.1 is needed; Rayfish's Mac app skips it and trusts the user who connected it.)
- **Linux:** straightforward — install Rayfish's service + our app.
- **License:** Rayfish is MPL-2.0 → we may bundle it; changes to Rayfish's own files must stay open source; our app's code can be anything.

---

## 3. The desktop app

### 3.1 Layout
```
┌───────────────────┬────────────────────────────────────┐
│ ● laptop          │  notes.md — on desktop              │
│ ● desktop         │                                     │
│   ▸ Documents     │  # My notes                         │
│   ▾ Projects      │  Formatted Markdown, code in        │
│       notes.md    │  colors, or a terminal.             │
│       app.py      │                                     │
│   ⚡ Services      │                                     │
│       :3000 web   │                                     │
│       :5432 db    │                                     │
│ ○ win-pc (off)    │                                     │
└───────────────────┴────────────────────────────────────┘
  ⌘K →  "notes" · "terminal desktop" · "paste from laptop" · "desktop 3000"
```
- **Sidebar:** my machines (● online, ○ off). Click a machine → its folder tree. Running services listed under each machine. Hides with a shortcut (e.g. ⌘B).
- **Main area:** the open file, or a terminal.
- **⌘K:** one search box for files, machines and actions.

### 3.2 Features
| Feature | Difficulty | Notes |
|---|---|---|
| Clipboard (text) | Easy | On demand first, automatic optional — §3.3 |
| Clipboard (images, files) | Medium | v2 |
| File tree | Medium (easier with Rayfish's SFTP) | Whole account (decided 2026-12-07) — the SSH account's rights are the real limit |
| Viewer (Markdown + code colors) | Easy if view-only | Solved problem; free, well-known components exist |
| Editor | Bigger job | v2 |
| Terminal on another machine | Medium (easier with Rayfish's SSH) | Windows opens PowerShell, Mac/Linux their own shell — commands differ, which is normal |
| Services list | Medium | Detect which ports are in use on each machine; click → open |
| Copy files between machines (drag & drop) | Medium | v2. Rayfish also has built-in file sending |

### 3.3 Clipboard: automatic or on demand (decided 2026-12-07: on demand first, automatic as an opt-in switch)
- **Automatic:** copy on the laptop → it is on the desktop instantly; just press paste there (like iPhone ↔ Mac copy-paste).
- **On demand:** copy on the laptop → nothing moves until I ask. On the desktop: ⌘K → "paste from laptop".
- **Risk of automatic:** everything I copy travels, including passwords.
- **Suggestion:** automatic, but skip copies from password managers (most label their copies as private — needs testing), plus an on/off switch.
- **Decision:** on demand by default; automatic only when I switch it on. The clipboard library (arboard) can't see the "private" label by itself, so the app needs a small extra check per system (Mac first).

### 3.4 Reaching services by port
- With the private network, any program works: browser → `http://desktop.home.ray:3000`, database tool → `desktop.home.ray:5432` — once the port is shared (Gotcha 0).
- **Gotcha 0 — every port starts closed:** Rayfish's firewall blocks all incoming TCP and UDP by default and lets only ping through. Each port must be opened first (`ray firewall add in allow -p tcp -P 3000 …`). The app's "share this port" button does this.
- **Gotcha 1 — "this machine only":** many web apps and databases accept connections **only from their own machine** by default (they listen on "localhost", `127.0.0.1`). Over the network they look switched off, and Rayfish never bridges them on purpose. **Fix:** the app's "share this port" button opens an **SSH tunnel** over Rayfish's terminal connection: the port then appears on my own machine (e.g. `127.0.0.1:13000`). This works through the app (or `ssh -L`), not for any program by the other machine's address. Rayfish's `--expose` / `--forward` would do it, but they exist only in `ray rootless`, a special Linux-only mode, not in the normal install. EdgeVPN has "tunnel TCP services".
- **So "share this port" does one of two things:** service listens on every address (`0.0.0.0` or `::`) → open the port in Rayfish's firewall; service listens on `127.0.0.1` only → SSH tunnel.
- **Gotcha 2 — Rayfish uses the newer address type (IPv6):** a service that only listens on the older type (IPv4) isn't reached directly. Rayfish's **IPv4 bridge** handles this automatically on **Mac and Linux** (TCP ports below 32768, only for services on `0.0.0.0`, and the port must still be opened in the firewall). On **Windows**, the service must also listen on IPv6 (`::`) — or the app shares the port through an SSH tunnel (Gotcha 1 fix). To test.

### 3.5 Versions
- **v1:** machines join with an invite; sidebar + file tree; view Markdown/code; terminal; text clipboard; services list + share port; ⌘K.
- **v2:** editing; drag & drop files between machines; images in the clipboard.
- **Maybe later:** phones (Rayfish already has an Android app; iOS code exists).

---

## 4. Network layer: three options

### 4.1 Option A — Rayfish (leading candidate, test first)
[Rayfish](https://github.com/rayfish/rayfish): free, open source (MPL-2.0), written in Rust, built on **iroh** (a networking library by the company n0). *"Your machines, on one private network, anywhere."* Checked 2026-12-06 in its README, security policy and source code (v0.5.21). Step-by-step test: [`rayfish-test-guide.md`](rayfish-test-guide.md).

| ✅ Good | Detail |
|---|---|
| Each machine has its own key | Networks are **closed by default**: *"one-time invitations, live approval, reusable fleet keys, and member removal."* |
| Remove one machine | Yes for **plain members** — no re-keying of the others (fixes EdgeVPN's biggest weakness). Not for coordinators (see catch below) |
| No single machine must stay on | Joining/removing needs a "coordinator" machine online. **My choice (option A, 2026-12-07): two trusted machines are coordinators**, so either one can let machines in; all others are plain members |
| Real installers | Signed and notarized **Mac app** (DMG); **Windows installer** (MSI) with a background service and tray icon, no WebView2 needed; Linux install script; Android app; iOS code exists |
| Built-in terminal and files | **Mesh SSH** with no keys to manage (*"keyless mesh SSH without replacing the host SSH server"*); off until turned on (`ray ssh on`), and each machine must be allowed per network; SFTP through the system's own `sftp-server` (Windows: only with the optional "OpenSSH Server" feature); on Windows it runs PowerShell as a chosen local user |
| More built in | File sending, firewall per machine (closed by default; opening a port is how a port is shared), names via **Magic DNS** (`desktop.home.ray`), exit nodes. (`--expose` / `--forward` exist only in `ray rootless`, a Linux-only mode — §3.4) |
| Works on hard networks | *"Peers connect directly when possible and use encrypted relays when they cannot"* → phone hotspots should work (see catch below) |
| Very active | Releases every few days (v0.5.21 on 2026-12-06); ~830 GitHub stars |
| Ready for a frontend | `ray-proto`: Rayfish's own protocol *"for the rayfish daemon/CLI and frontends (e.g. the Tauri UI)"*. One question, one answer — no live events, so the app polls. Use it from Rayfish's code at a fixed tag (the crates.io copy is old) |

| ⚠️ Catch | Detail |
|---|---|
| **Very young, mostly one person** | Started June 2026; about 95% of commits by one developer. If they stop, it stalls (we could take over the code — MPL-2.0). |
| **Not audited** | README: *"experimental, pre-1.0 software and has not had an independent security audit. Do not rely on it for critical systems yet."* |
| **Relays run by a company, by default** | When a direct link fails, encrypted traffic goes through iroh's default relays, run by **n0**. They can't read content, but see which machines talk and when. Can be replaced by my own relay (= a server) or the Rayfish author's relay. **No simple "off" switch found in the code** — turning relays off would need our own build. |
| **Lookup uses outside servers too** | Machines find each other via **BitTorrent's public DHT** (no company) **plus n0's lookup server** (replaceable) **plus same-Wi-Fi discovery** (mDNS). |
| IPv6 addresses | Long addresses → use names. IPv4-only services need the bridge (Mac/Linux) or extra setup on Windows (§3.4). |
| **Coordinators can't be removed** | A coordinator holds the network key. Rayfish can't take it back: `ray kick` refuses coordinators and `ray admin` has no "revoke". A lost or stolen coordinator → reset and create a fresh network. I accept this (option A: only two trusted coordinators). |
| Phones send crash reports | Android sends crash reports unless switched off. No telemetry found on desktop (auto-update is opt-in, from GitHub). |

### 4.2 Option B — EdgeVPN (backup, test guide ready)
[EdgeVPN](https://github.com/mudler/edgevpn): free, open source (Apache-2.0), a private network with no central server, built on libp2p (the networking toolkit behind IPFS). Step-by-step test: [`edgevpn-test-guide.md`](edgevpn-test-guide.md).

Checked 2026-12-06 (repo, docs, issues, code):

| ✅ Good | Detail |
|---|---|
| Mature-ish | Since 2021; v0.37.4 released 2026-12-04; ~2,100 GitHub stars |
| Windows / macOS / Linux | Release downloads for all three (+ Homebrew on Mac) |
| Same Wi-Fi without internet | LAN discovery (mDNS) is on by default |
| Ports and files built in | "Tunnel TCP services" (like ngrok); send/receive files |
| Can be built into another app | Official "use as a library" guide (Go) |
| No company relays | Nothing relays my traffic (but see "No relayed traffic" below) |

| ⚠️ Concern | Detail |
|---|---|
| **One shared password for the whole network** | The network "token" is the whole security boundary. Docs: *"The only way to revoke a leaked token is to generate a new one and restart"* every node. Optional extras exist (peer allowlist; experimental "PeerGuard"). |
| **Not security-audited** | Author: *"don't use and rely on it for sensible traffic and not even for production environment!"* |
| **Windows looks shaky** | Open issue [#973](https://github.com/mudler/edgevpn/issues/973) (Jan 2026): *"linux can't ping windows"*, no replies. Windows needs `wintun.dll`. |
| **Mac needs a trick** | Default network-card name fails on Mac; needs `--interface utunN` (handled in the test guide). |
| **No relayed traffic** | Helper nodes only help machines find each other: *"It is not a fallback data path for the VPN."* → hotspots can fail (B1). |
| **Uses the public IPFS network to find peers** | Public IPFS DHT + its bootstrap peers (run by others). |
| Slow first connect; chatty | *"Wait at least 5 mins"*; every network message goes to all peers |

**Fixing the shared password inside the app:** every machine gets its own key in the app; terminal, files and clipboard only answer machines I approved.

### 4.3 Option C — my own agent on HyperDHT (original design)

**One sentence:** every machine runs the same small agent; each agent announces its own public key on the public HyperDHT, connects **directly** to every other machine by key, and moves IP packets between a local virtual network card (TUN) and those direct links. No hub, no coordinator, no machine is special.

Inspiration: **[nospoon](https://github.com/jjacke13/nospoon)** proves that "TUN + HyperDHT + Noise" works on Linux, macOS, Windows and Android. It is **not** used as-is: its design is one server + clients (clients reach each other only *through* the server — `js/lib/server.js`), which is exactly the single server I want to avoid, and it sends packets over a reliable stream (TCP-over-TCP slowdown). This design keeps nospoon's idea and fixes both.

| # | Block | How | Feasible? |
|---|---|---|---|
| 1 | **Identity** | One keypair per machine (HyperDHT / Noise). Private key never leaves the machine. | ✅ Library feature |
| 2 | **Membership list** | Signed list `{pubkey, mesh IP, name, added/revoked}`. Each machine stores a copy on disk. | ✅ Plain data + signatures |
| 3 | **Joining** | `mesh invite` → short-lived one-time token; new machine `mesh join <token>` while one existing member is online. | ✅ Needs one member online *at join time only* |
| 4 | **Spreading changes** | Any connected pair **gossips** the list; newest signed entries win. Offline machines catch up when they reconnect to anyone. | ⚠️ Doable; conflict rules + revocation need care |
| 5 | **Being findable** | Each agent announces its own key on the DHT (`dht.createServer().listen(keyPair)`). | ✅ Library feature |
| 6 | **Connecting** | Each agent dials every member by public key (`dht.connect(pubkey)`); one link per pair (lower key keeps the link if both dial). Reject any key not on the list (HyperDHT `firewall` hook). | ✅ Library features |
| 7 | **Carrying packets** | One TUN per machine, one flat subnet. Destination IP → member → its link. Packets sent as **encrypted unordered messages** (`secret-stream` `send` / `trySend` / `on('message')`) — UDP-like, avoids TCP-over-TCP. | ⚠️ API exists; packet-size/MTU behaviour must be tested. Fails silently if the link isn't a UDX (UDP) stream |
| 8 | **Optional relay through a peer** | If two members can't punch through (both symmetric NAT), route via any **other member that happens to be online** (HyperDHT `relayThrough` + blind-relay). Opportunistic, never required. | ⚠️ Library supports it; picking a relay member is my code |
| 9 | **Same LAN** | HyperDHT already races a LAN shortcut with hole punching. | ⚠️ Handshake still needs the internet (§5) |
| 10 | **Names** | Generate `/etc/hosts` entries from the list (`laptop`, `desktop`…). | ✅ Simple |
| 11 | **TUN per OS** | Linux `/dev/net/tun`, macOS `utun`, Windows **Wintun** (signed by WireGuard LLC). nospoon shows all three work. | ⚠️ Per-OS code; needs root / Administrator, run as a service |
| 12 | **Survive sleep, Wi-Fi changes, IP changes** | Re-announce and re-dial on network change; the DHT finds the new address by key. | ⚠️ Doable; the fiddly part of any VPN |

**Ideas to improve Option C** (brainstormed 2026-12-06, not researched):
- **IPv6 upgrade:** phone networks often give real IPv6 addresses without NAT. Once two machines are connected any way, swap IPv6 addresses and try a direct IPv6 link — may get around B1 on hotspots.
- **Many-port hole punching:** when both sides are symmetric NAT, each opens ~256 ports and probes (the "birthday" trick). Could turn B1 from "fails" into "sometimes slow". Hacky; some NATs block it.
- **Owner key for the member list:** one offline owner key signs the list with a version number; highest valid version wins. Removes gossip conflict rules (block 4).
- **Remember last-known addresses:** try peers' last-known addresses first, so connections can start even when the public DHT is unreachable (softens B3).
- **Relay at the packet level:** a member with a direct link forwards encrypted packets for members without one.

**Lighter variant (exists today, no code):** [Holesail](https://github.com/holesail/holesail) gives per-port tunnels on HyperDHT — `holesail --live 22` → connection string → `holesail <string>` elsewhere. No hub, no root. The string is the shared secret. Useful for testing Option C's coverage.

### 4.4 Comparison
| | A — Rayfish | B — EdgeVPN | C — own HyperDHT agent |
|---|---|---|---|
| Exists today | ✅ | ✅ | ❌ Must be built |
| Joining | ✅ Single-use invites, approval | One shared password | My code |
| Remove one machine | ✅ Just that one (plain members; a coordinator only by re-creating the network) | Re-key every machine | My code |
| Mac | ✅ Signed app | ⚠️ Command line + trick | Must be built |
| Windows | ✅ Installer + service + tray | ⚠️ Open bug #973 | Must be built |
| Terminal + files built in | ✅ SSH + SFTP (Windows SFTP needs the optional OpenSSH Server) | ❌ | ❌ |
| Phone hotspots / strict Wi-Fi | ✅ Via relays (company-run by default) | ❌ Can fail | ❌ Can fail (relay only via a third member) |
| Same Wi-Fi, no internet | ✅ mDNS | ✅ mDNS | Extra work |
| Outside services used | BitTorrent DHT + **n0 lookup + n0 relays** (replaceable) | Public IPFS DHT | HyperDHT (bootstrap run by Holepunch) |
| Maturity | ⚠️ 6 months old, mostly one developer | Since 2021 | — |
| Security audit | ❌ | ❌ | ❌ |
| App languages | Rust + TypeScript (Tauri) | Go + TypeScript (Wails) | JavaScript/TypeScript (Electron) |

**Decision rule (after §9 step 0):**
1. Rayfish passes on all three systems **and** I accept n0's relays as an encrypted fallback (or replace them later) → **A**.
2. Rayfish fails, or relays are unacceptable → **B** if EdgeVPN passes, including Windows.
3. Both fail → fix one of them, or **C**.

---

## 5. What is **not** feasible (blockers) and what is limited

In plain words: without any server, a few network combinations will never connect, and some things need extra care. Rayfish removes some of these **by using relays** — which reintroduces a third party (n0) unless I run my own relay.

### 5.1 ❌ Not feasible — blocked by physics or by the goal's own rules
| # | Blocker | Why it can't be solved | What happens |
|---|---|---|---|
| B1 | **Two members both behind symmetric NAT, and no third member online that both can reach** | Hole punching can't open a path (HyperDHT aborts: `HOLEPUNCH_DOUBLE_RANDOMIZED_NATS`). The only fix is a relay that is always there = a server or a third party. | **A (Rayfish):** solved via n0's relays (third party) or my own relay (server). **B (EdgeVPN):** relays never carry VPN traffic → disconnected. **C:** disconnected until a relay-capable member comes online. Mobile hotspots and some hotels/offices are often symmetric. |
| B2 | **A member on a network that blocks UDP** | HyperDHT and its relays are UDP-only (confirmed in code). A TCP path needs a reachable TCP endpoint = a server or a third party. | **A:** iroh relays run over ordinary web connections → likely works via relays (to test). **B:** libp2p also supports TCP — untested. **C:** isolated. |
| B3 | **Zero dependence on outside infrastructure** | **A:** BitTorrent DHT + n0's lookup server + n0's relays by default (replaceable with my own = servers). **B:** public IPFS DHT + bootstrap peers. **C:** HyperDHT bootstrap nodes (`node1–3.hyperdht.org`) run by **Holepunch**. Running my own = an always-on server. | If the public lookup is unreachable, *new* connections can't start; existing links keep working. No SLA. |
| B4 | **Guaranteed connectivity everywhere** | Follows from B1 + B2: without an always-present relay, some network combinations will always fail. | **A** gets close **if** relays are accepted. Otherwise coverage is "most networks", measured by testing. |
| B5 | **Joining with every other member offline** | A new machine needs someone to admit it. | **A:** one of my two coordinators must be online (option A, §4.1). Making every machine a coordinator would avoid this, but then no machine could ever be removed. **B:** the token can be copied over by hand. **C:** one member must be on. |
| B6 | **Work device without IT approval** | Policy, not technology: policy follows the device on any network; endpoint security sees tunnel adapters, daemons and DHT traffic. Workarounds for a work block = circumventing employer controls. | Out of scope. Work device stays out unless IT approves (template in §8). |

### 5.2 ⚠️ Feasible but limited — accepted trade-offs
| # | Limit | Detail |
|---|---|---|
| L1 | **Internet needed even on the same LAN** | A and B have same-Wi-Fi discovery (mDNS) — likely solved, to test. C: needs extra work. |
| L2 | **Relay availability** | A: relays always there (company-run by default). B: none. C: only if a third member is online. |
| L3 | **Full mesh grows N²** | N machines → N·(N−1)/2 links. Fine for ~10 personal machines. EdgeVPN is also "chatty". |
| L4 | **Removing a machine** | A: remove one plain member; others update from the network's signed record. A coordinator can't be removed: losing one means resetting and creating a fresh network. B: new token on every machine. C: gossip delay. App-level keys (§6) add a second lock either way. |
| L5 | **Speed** | Direct link ≈ sender's upload. Relayed traffic (A) is slower. A (Rust) and B (Go) are likely faster than a JS agent (C); not measured. |
| L6 | **MTU** | Encryption overhead → packet size must fit or large transfers stall. A/B handle it; C must measure. |
| L7 | **Admin rights / service install** | The network card needs admin/root on every OS → the network service installs once with admin rights (§2.2). |
| L8 | **Sleep = off** | A sleeping machine is unreachable; others unaffected. |
| L9 | **Metadata** | Public keys and IP addresses are visible to lookup networks. With A's relays, n0 also sees **who talks to whom and when** while relayed. Content stays end-to-end encrypted. |
| L10 | **IPv6** | A is IPv6-based (IPv4 bridge on Mac/Linux, §3.4). B has an IPv6 guide. C: HyperDHT appears IPv4-only. |
| L11 | **Build effort** | Network: A and B exist; C ≈ weeks. **The desktop app is the bigger project:** first working version ≈ weeks, polished on three systems ≈ months (rough guess) — less with A, since terminal and files are built in. |
| L12 | **Terminal = full control** | Opening a terminal on a machine = full control of it. See §6. |
| L13 | **Unsigned-app warnings** | macOS and Windows warn about apps without a paid developer signature. For my own machines I can allow it manually. |
| L14 | **Services that only listen on localhost / IPv4** | Invisible over the network until shared through the app (§3.4). Localhost-only services are reachable only through the app's SSH tunnel, not by any program at the machine's address. |
| L15 | **Clipboard needs a logged-in user** | It runs as me (§2.2). Locked screen is fine; right after a restart, I must log in once. |
| L16 | **Young building blocks** | Rayfish (6 months, one main developer), Wails v3 (stable since October 2026) → pin exact versions; keep backups (EdgeVPN, Tauri/Wails). |
| L17 | **Building as a non-developer** | AI coding agents write the code; I test on my machines. A developer should review the security-critical parts (terminal access, app-level keys) once before I trust it on important machines. |

**Bottom line:** the plan meets the goal — no server I run, no hub, survivors keep working, one app with files, terminal, clipboard and port access. **With Rayfish it also works on hard networks, at the price of company-run relays as a fallback.** Without relays (EdgeVPN, own agent), it works only where UDP passes and not both sides are symmetric NAT.

---

## 6. Security checklist
- **Terminal = house keys.** Every machine allows the terminal, so who can reach it matters most.
- **Terminal runs as a normal user, not as admin** (Rayfish's mesh SSH maps to a chosen local user). Careful: by default Rayfish lets in any account except `root` (Mac/Linux) or administrators (Windows), but **an access rule that names an account (`-u <user>`) or uses `-u '*'` can log in as that administrator**. On Windows most home accounts are administrators, so naming my usual account gives the terminal admin power. To avoid it: on Windows, create a standard (non-admin) local account and name only that one; never use `-u '*'`; on Mac/Linux, never name `root`.
- **Only the network service has admin rights.**
- **Rayfish SSH access:** off by default (`ray ssh on`); grant only my own machines, per network; review with `ray ssh` settings.
- **SSH host keys:** the app remembers each machine's SSH fingerprint the first time and refuses to connect if it changes.
- **Coordinator machines hold the network's key** (Rayfish) → only two of my own trusted machines are coordinators (option A). They can't be removed; a lost or stolen one means resetting and creating a fresh network.
- **Relays (Rayfish):** decide whether n0's relays are acceptable (§10). They see metadata, not content.
- **App-level per-machine keys:** clipboard and anything my app adds only answer machines I approved — a second lock on top of the network.
- Optional: the first time a new machine opens a terminal, show an "Allow?" prompt on screen.
- Clipboard: on demand by default; skip password-manager copies; on/off switch for automatic.
- File tree: whole account (decided 2026-12-07) — the SSH account's own rights are the real limit, and the terminal gives full access anyway.
- **Markdown viewer must strip embedded web content** (HTML, iframes, scripts) from files it opens — a malicious file must not be able to run code in the app.
- **The app's parts must not accept commands from other programs** on the same machine (Rayfish checks which user is asking before any change — though any local user can read its status; my app must do the same).
- Turn off Android crash reports in Rayfish if phones are added later.
- **EdgeVPN (backup):** the token is a master password; its dashboard/API has no password — keep it on `127.0.0.1` only, never `0.0.0.0`; don't run it at all inside the app.
- Private keys stay on-device; never in a repo or chat.
- Invite codes: Nestwork makes only one-time, short-lived ones. Rayfish also supports reusable invites (`InviteCreate{reusable}`); Nestwork does not use them.
- Default-deny firewall on the private network; open only needed ports. Rayfish's per-machine firewall already starts this way: only ping comes in until a port is opened.
- Pin exact versions of every building block (Rayfish, Tauri/Wails, libraries) and review updates.
- Holesail connection strings = passwords.

---

## 7. Alternatives considered (and why not)

| Option | Why not chosen |
|---|---|
| **Tailscale / NetBird (hosted)** | Easiest; works on most networks incl. UDP-blocked ones via TCP/443 relays — but needs an account with a third party (coordination + relays). Rayfish gives similar coverage **without an account or coordination server** (only relays are third-party). |
| **Wave Terminal** (app layer) | Closest existing app: free, open source, Win/Mac/Linux, no account; terminal + remote folder browsing + Markdown/code preview + file copy. Not chosen: connects via SSH so needs a network path; no shared clipboard; not one bundled app. **Good UI reference.** |
| **VS Code Remote** | Files + terminal + preview, very capable, but not minimal and needs an SSH path. |
| **KDE Connect** | Clipboard sharing, but mostly same-network only. |
| **"App only, no network layer"** (idea 2026-12-06) | Simpler, but other programs couldn't reach ports → **dropped**, I need web APIs / databases by port. |
| **nospoon (as designed)** | One server + clients → single server; reliable-stream framing → slow under loss. Used as **reference** for Option C. |
| **nospoon, one server per machine** | N instances and N subnets per machine, N² configs. Own agent (Option C) is cleaner. |
| **Skein** (found 2026-12-06, not checked) | Small Go mesh VPN for 2–5 of my own machines, Linux + Windows, with forwarding through a third machine. No Mac mentioned. |
| **MyOwnMesh** (found 2026-12-06, not checked) | Desktop mesh app (Rust + Tauri) using WebRTC; members don't forward traffic; not a full network card. |
| **Warren — Loa212** (found 2026-12-06, not checked) | Terminal across my own machines, menu-bar app, xterm.js. LAN by default; needs Tailscale/Cloudflare for remote. UI reference. |
| **Hyprspace** | libp2p + TUN mesh like EdgeVPN. Not checked. |
| **Headscale, self-hosted DERP, coturn / pion-turn** | All need an always-on reachable host = a server. |
| **Router as VPN hub** | Single hub; not every setup has a capable router. |
| **Plain WireGuard** | No discovery or hole punching; hub-and-spoke = single server. |
| **Nebula** | Needs known reachable UDP endpoints → breaks when addresses change and nobody is reachable. |
| **tinc 1.1 / Yggdrasil** | Need a reachable node (port forward) — or Yggdrasil community public peers (= third-party relays). tinc 1.1 still prerelease. |
| **DIY gossip mesh on plain WireGuard** | Same "who introduces after IP changes" problem; DHT-based tools solve it. |
| **hypertele** | Archived (bitfinexcom). |

Reference — why Tailscale "just works": WireGuard + always-on coordination server + STUN + worldwide relays over HTTPS/443. A public DHT replaces the coordinator; **only relays** fix B1/B2 — Rayfish uses n0's, EdgeVPN and Option C have none.

---

## 8. Work devices
- A company laptop on a personal mesh needs **IT approval** — on any network (office, home, coffee shop).
- Default: work device stays out; at work use a personal device (guest Wi-Fi / hotspot).
- Request template:
  > I need access from **[device/network]** to **[service + destination]** for **[purpose]**, involving **[data class]**. Direction: **[work → home / home → work]**. May a managed device connect to a personally owned endpoint for this? Is there an approved VPN / remote-access tool instead? If testing is allowed: which endpoint, protocol, port and test window?

---

## 9. Proof-of-concept plan

Test the network part first — especially Windows and the phone hotspot — before building any app.

**Status 2026-12-07:** step 0's guide is written but I haven't run it yet. The steps after it are planned in detail in [`headless-core-plan.md`](headless-core-plan.md): first a **headless** version (Rust engine + `nestwork` command line, no window) on Mac and Linux; Windows and the window come later.

| Step | Build / test | Pass = |
|---|---|---|
| 0 | **Rayfish** on Mac (signed app) + Windows (installer) + Linux (install script): create a network, invite the others, ping by name, open a terminal over mesh SSH, open a web page by port, turn one machine off, put one laptop on a phone hotspot, try same Wi-Fi without internet. Note whether a connection is direct or relayed. Step by step: [`rayfish-test-guide.md`](rayfish-test-guide.md) | All three systems connect; I know which networks need relays |
| 0b | **EdgeVPN** — step by step: [`edgevpn-test-guide.md`](edgevpn-test-guide.md) | Backup works on all three systems; I know which networks fail |
| 0c | *(optional)* **Holesail** SSH on the same networks | Compares Option C's coverage |
| 1 | **Decide the network base** with the rule in §4.4 — including the relay decision | A, B or C chosen |
| 2 | App shell on one system — **Tauri** (with Rayfish) or **Wails** (with EdgeVPN): app + network service in one installer | Two machines show up in the sidebar |
| 3 | File tree + viewer (over SFTP with Rayfish) | Browse and open Markdown/code on another machine |
| 4 | Terminal (over mesh SSH with Rayfish) | Run commands on another machine |
| 5 | Clipboard (text) | Copy on one, paste on another |
| 6 | Services list + "share this port" | Open `desktop.home.ray:3000` from the laptop (port opened in Rayfish's firewall); a localhost-only app through the app's SSH tunnel; a Windows service (later) |
| 7 | ⌘K palette | Jump to files, machines, actions |
| 8 | Remove a machine (a plain member, not a coordinator) + app-level approval | A removed machine can no longer open a terminal |
| 9 | All three systems as installers; sleep/wake; Wi-Fi → hotspot | Reconnects without manual steps |
| 10 | v2: editing, drag & drop, images in clipboard | — |

If Option C is chosen, steps 2+ sit on top of the original agent plan: agent v0 on 2 Linux machines (hard-coded keys, TUN + `send`/`on('message')`, measure MTU) → 3 machines full mesh → signed member list + invite/join/revoke → macOS `utun` + Windows Wintun as a service → network changes → optional relay via a third member → LAN discovery.

---

## 10. Open questions
- **Relays (the big one):** do I accept n0's relays as an **encrypted fallback** when a direct link is impossible (makes hotspots work; n0 sees who talks to whom, not content)? Or no relays at all (some networks fail)? Or my own relay later (= a server)?
- **Rayfish's maturity:** OK to build on a 6-month-old project, mostly by one developer? (We can take over its code if needed — MPL-2.0.)
- ✅ *Answered 2026-12-07:* **Coordinators** → option A: two trusted coordinators, all other machines plain members; a lost coordinator means re-creating the network (§4.1).
- ✅ *Answered 2026-12-07:* **Clipboard:** automatic (skip passwords + on/off switch) or on demand? → on demand first, automatic optional (§3.3)
- ✅ *Answered 2026-12-07:* **File tree:** whole disk or chosen folders? → whole account
- ✅ *Answered 2026-12-07:* **Windows:** later; Mac and Linux first.
- How many machines?
- Which of my networks connect directly, and which need relays? (§9 step 0)
- Phones ever? (Rayfish has Android; iOS code exists.)
- Who builds it — me with AI coding help, or someone hired? Who reviews the security-critical parts (L17)?
- Pay for app signing (Apple $99/year; Windows similar)? On Mac this also decides how Rayfish is bundled (§2.5).
- **App name:** shortlist checked 2026-12-06 — **Nestwork** and **Homefold** (no networking app found; Nestwork: mind Google's "Nest Wifi" trademark), **Atoll** and **Hypha** (partial overlaps). Taken in this space: Warren, Burrow, Skein, Sett, Rookery, Byway, Peerloom, OwnMesh. Use a working name until publishing; then check domain, app stores, trademark.

---

## Sources (checked 2026-12-05 / 2026-12-06)
- **Rayfish** (checked 2026-12-06, source v0.5.21): https://github.com/rayfish/rayfish — README, [SECURITY.md](https://github.com/rayfish/rayfish/blob/master/SECURITY.md), [CHANGELOG](https://github.com/rayfish/rayfish/blob/master/CHANGELOG.md) (IPv4 bridge), source: `src/transport.rs` (n0 relay defaults, BitTorrent Mainline lookup, n0 pkarr/DNS lookup), `src/config/schema.rs` (relay/discovery overrides), `ray-proto/Cargo.toml` (frontend protocol) · docs: https://rayfish.xyz/docs · iroh: https://iroh.computer
- **EdgeVPN** (checked 2026-12-06): https://github.com/mudler/edgevpn — releases (v0.37.4, 2026-12-04), docs: [security model](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/explanation/security-model.md), [relays and hop nodes](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/how-to/relays-and-hop-nodes.md), [discovery and NAT](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/explanation/discovery-and-nat.md), [when not to use it](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/explanation/when-not-to-use-edgevpn.md), [use as a library](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/how-to/use-as-a-library.md), [tunnel TCP services](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/how-to/tunnel-tcp-services.md) · Windows issue: https://github.com/mudler/edgevpn/issues/973 · macOS `utun` rule: `syscalls_darwin.go` in https://github.com/mudler/water
- **App building blocks — Rayfish path** (checked 2026-12-06): Tauri https://github.com/tauri-apps/tauri (v2.13.0) · Tauri plugins https://github.com/tauri-apps/plugins-workspace · russh https://github.com/warp-tech/russh (moved from Eugeny/russh) · russh-sftp https://github.com/AspectUnk/russh-sftp · arboard https://github.com/1Password/arboard · listeners https://github.com/GyulyVGC/listeners
- **App building blocks — EdgeVPN path** (checked 2026-12-06): Wails v3.0.0 https://github.com/wailsapp/wails/releases/tag/v3.0.0 · kardianos/service https://github.com/kardianos/service · go-pty https://github.com/aymanbagabas/go-pty · golang-design/clipboard https://github.com/golang-design/clipboard · gopsutil https://github.com/shirou/gopsutil
- **Screens (both paths):** xterm.js https://github.com/xtermjs/xterm.js · Shiki https://github.com/shikijs/shiki · react-markdown https://github.com/remarkjs/react-markdown · cmdk https://github.com/dip/cmdk
- Wave Terminal (checked 2026-12-06): https://www.waveterm.dev · https://github.com/wavetermdev/waveterm
- Found while name-hunting (not checked): Skein https://github.com/Utsav-X-bit/Skein · MyOwnMesh https://github.com/mrjeeves/MyOwnMesh · Warren https://github.com/Loa212/warren
- HyperDHT: https://github.com/holepunchto/hyperdht — bootstrap + NAT types (`lib/constants.js`), hole punching, LAN shortcut, `relayThrough`, no TCP (`lib/connect.js`), `firewall` hook (README)
- hyperswarm-secret-stream: https://github.com/holepunchto/hyperswarm-secret-stream
- nospoon (reference only): https://github.com/jjacke13/nospoon · hyperdht-cpp: https://github.com/jjacke13/hyperdht-cpp
- Holesail: https://github.com/holesail/holesail
- hypertele (archived): https://github.com/bitfinexcom/hypertele
- Nebula static host map: https://nebula.defined.net/docs/config/static-host-map/
- Tailscale firewalls: https://tailscale.com/kb/1181/firewalls · NetBird: https://docs.netbird.io/about-netbird/ports-and-firewalls
- coturn: https://github.com/coturn/coturn · pion/turn: https://github.com/pion/turn
- tinc 1.1: https://www.tinc-vpn.org/documentation-1.1/ · Yggdrasil: https://yggdrasil-network.github.io/configuration.html
- Wintun: https://www.wintun.net
