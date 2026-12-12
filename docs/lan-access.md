# Reach your machines' services (open networks)

Nestwork connects your machines like a home network: a program on one machine (a web server, a
file share, a game server, SSH) can be used from the others. In the examples the network is
`home`; use the name of yours.

## 1. What "open" means

An open network is like your home Wi-Fi. Its machines, including ones that join later, can reach
every service on this machine that listens on the network. Nestwork adds one rule to Rayfish's
firewall per open network, letting in all traffic from that network's machines. A machine on a
closed network can still get in if it also shares an open network with this one.

The mesh uses IPv6 only, so it matters which address a service listens on:

- `::`, or both `::` and `0.0.0.0`: reachable on every port and protocol.
- `0.0.0.0` only (IPv4): TCP only, on ports below 32768. On Windows only on open networks (see
  [IPv4-only programs on Windows](#ipv4-only-programs-on-windows)).
- `127.0.0.1` only: private. To use it from another machine, run
  `nestwork forward <machine>:<port>` on that machine.

Networks made by Nestwork, or by `ray create` without `--open`, let in only machines a coordinator
invites or approves. Invite only your own machines. Do not open a network made with
`ray create --open`: anyone who has its id can join it.

### IPv4-only programs on Windows

On Linux and macOS, Rayfish passes mesh connections on to programs that listen on `0.0.0.0` only.
On Windows it does not, so Nestwork's engine (in the app or `nestwork daemon`) does. It passes on a
port when:

- the network is open, and Rayfish is not on standby;
- a program listens on `0.0.0.0` on that TCP port, below 32768, and nothing listens on `::` there;
- no program listens there on one of this machine's own IPv4 addresses (such as `192.168.1.4`);
- it is not Rayfish's mesh SSH port (22 by default) or 30022;
- Windows Firewall does not block that program on a Private network (below);
- the `ipv4_bridge` setting is on.

The engine listens only on this machine's mesh address on each open network. The program sees the
connection come from this machine's own LAN address. A program on `127.0.0.1` only is never passed
on. Changes show within about 30 seconds (firewall and address changes within about 90). Limits:
64 ports; 64 connections per port; 32 per machine; 256 in all; a connection idle for an hour is
closed. Rayfish's firewall still decides who gets in.

If a program cannot listen on `::` on a port the engine passes on, stop it, wait 30 seconds and
start it again.

Windows Firewall does not see these connections, so the engine checks it itself. It does not pass
on a program that Windows Firewall blocks for the Private profile, and when in doubt it treats a
rule as blocking. `nestwork services` then says `no (Windows Firewall blocks this program)`. To fix
it, remove the block rule in `wf.msc` (Inbound Rules). If Windows asks whether to let Nestwork
accept connections, choose Allow: a block rule for Nestwork stops these connections too.

To turn the bridge off, add this to `%USERPROFILE%\.nestwork\config.toml` (no restart needed):

```toml
[services]
ipv4_bridge = false
```

If `config.toml` cannot be read or the value is not `true` or `false`, nothing is passed on.

## 2. Which networks are open

`nestwork join`, `nestwork invite create <network>` and the macOS app's setup open the network they
join or create. They say so if a deny rule is in the way (section 3) or opening fails.

These stay closed until you run `nestwork open <network>`:

- a network joined with `ray join`;
- a network made with `ray create` that you have not invited into with `nestwork invite create`;
- a join that waits for a coordinator (Nestwork tells you to open it once you are let in);
- a network this machine was on before Nestwork v0.2.0. Upgrades open nothing; the next
  `nestwork invite create` for it opens it.

## 3. Open and close a network

```sh
nestwork open home
nestwork close home
```

You can leave out the name if this machine is on only one network. Both need Rayfish operator
rights:

- macOS and Linux: run `sudo ray set-operator $USER` once.
- Windows: run `ray set-operator <your Windows user name>` once, in a terminal opened as
  Administrator.
- Mac with the Rayfish app: connect the Rayfish app as this macOS user.

### The warning

Each time Nestwork opens a network, it prints:

```text
Machines on "home" can now reach every service on this machine that listens on the network, as on a home Wi-Fi: web servers, file shares, game servers, SSH. Machines that join "home" later can too. Services that listen only on 127.0.0.1 (localhost) stay private.
Close it again with `nestwork close <network>` (network "home").
```

On Windows it adds, before `Close it again …`:

```text
Windows file sharing and Remote Desktop, if they are turned on, are reachable too (they ask for a password unless that was turned off).
```

If you do not want that, turn those services off or close the network.

### When `open` changes nothing

If the network is already open, Nestwork says so. If a Rayfish deny rule blocks some machines on the
network, the open rule would override it, so Nestwork lists the deny rules, changes nothing and
exits 1. To open it anyway:

```sh
nestwork open home --override-deny
```

This deletes a deny rule for exactly this network. Other deny rules stay but no longer apply to the
network's machines.

### What `close` does

`nestwork close` removes only the rule `nestwork open` added. Then it tells you what still lets the
network's machines in: mesh SSH, the system info port (§4), a port you shared, a rule the network
suggested, or a Rayfish firewall that is off. It exits 0 when only mesh SSH or the system info port
is left, and 1 when something else still lets them in (for a shared port it gives the
`nestwork unshare` command).

## 4. See what is open

`nestwork status` shows each network in the ACCESS column:

```text
NETWORK  ROLE         ADDRESS    PEERS  ONLINE  ACCESS  NOTES
home     coordinator  fd00::1:1  2      0       open    1 join request(s) waiting
work     member       fd00::2:1  1      0       closed
lab      member       fd00::3:1  0      0       closed
```

| ACCESS | Meaning |
|---|---|
| `open` | The rule that `nestwork open` adds is there. |
| `open (all networks)` | A Rayfish rule lets in every machine on every network. |
| `open (suggested by the network)` | This machine accepted the coordinator's rule that lets everyone in. `nestwork close` does not remove it. |
| `open (default allow)` | Rayfish's firewall lets every network in by default. |
| `open (firewall off)` | Rayfish's firewall is off. |
| `closed` | Machines reach only the ports you share, unless they also share an open network with this machine. |
| `?` | Nestwork could not read Rayfish's firewall; the line under the table says why. |

`nestwork services` lists the TCP ports listening here. Its MESH column says whether your machines
can reach each one: `yes (open to "home")`, `shared: …`, `not shared`, `no (loopback only)`,
`no (IPv4 only)`, and on Windows `yes (bridged by Nestwork)`,
`no (Windows Firewall blocks this program)` or `? (IPv4 only)` (§1).

Port 47318 on the mesh addresses belongs to Nestwork: its engine tells other devices this machine's
operating system there (README, "Each device's operating system").

### The system info port rule

The Nestwork engine adds one Rayfish rule per network this machine is on, so that network's
machines can reach TCP port 47318 and nothing else:

```text
in allow tcp 47318 any <network>
```

- It checks at start and once a minute, and adds the rule only where it is missing. A network named
  `any` never gets it.
- It adds no rule where a deny rule may block TCP 47318 for that network's machines, because the
  new rule would override it. A deny rule you add later on another network does not override the
  rule for a machine on both networks; add the deny rule for this rule's network too.
- It needs Rayfish operator rights, which only `install.sh --with-rayfish`,
  `install.ps1 -WithRayfish` and the Mac app's Rayfish setup give. Otherwise run
  `sudo ray set-operator $USER` (Windows: `ray set-operator <user>` in an Administrator
  PowerShell).
- If you remove the rule, the engine adds it back once. To keep the port closed on a network for
  good, add a deny rule:
  `ray firewall add in deny --protocol tcp --port 47318 --network <network>`.

`nestwork share 47318` and `nestwork unshare 47318` refuse this port, and `nestwork close` never
removes the rule. `nestwork status` shows it in one line, for example
`System info port (TCP 47318): open to "home"; a deny rule closes it on "work"; no rule for
"lab".`.

The rule stays after the engine stops, after Nestwork is uninstalled and after `ray leave` (§7).

On Windows, Windows Firewall must let the port in too. The `Nestwork-Mesh-In` rule (§6) does;
without it, other devices show no OS for this PC.

## 5. Reach a machine

- By name: `<host>.<network>.ray`, for example `desktop.home.ray`. NAME in `nestwork peers` usually
  shows `<host>`.
- By mesh address (IPv6), which `nestwork status` shows on that machine. In a URL, use square
  brackets: `http://[fd00::1:1]:8000/`. With `curl`, add `-g`.

## 6. The computer's own firewall

The computer's own firewall can also stop your machines. Nestwork checks it on Windows and Linux,
read only, and shows a hint after `nestwork open`, `join` or `invite create` and in
`nestwork status`. It never changes the firewall and never runs as Administrator or root.

### Windows

Windows usually counts Rayfish's network as public, and Windows Firewall then blocks most services.
Nestwork uses one rule, `Nestwork-Mesh-In` in the group `Nestwork`, which lets in all traffic
between mesh addresses (`200::/7`) only. When it is missing or off, Nestwork's hint says:

```text
Windows Firewall may block your machines: it is on for public networks (Windows usually counts Rayfish's network as public), and its Nestwork-Mesh-In rule, which lets them in, is missing or turned off.
To add the rule, run this once in PowerShell opened as Administrator:
```

followed by this script, which is always the same:

```powershell
& {
$ErrorActionPreference = 'Stop'
$name = 'Nestwork-Mesh-In'
$rules = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq $name })
if ($rules.Count -gt 1) { throw 'Multiple firewall rules own the Nestwork rule name.' }
if ($rules.Count -eq 1 -and $rules[0].Group -cne 'Nestwork') { throw 'An unrelated firewall rule owns the Nestwork rule name.' }
$p = @{ Direction = 'Inbound'; Action = 'Allow'; Enabled = 'True'; Profile = 'Any'; Protocol = 'Any'; LocalAddress = '200::/7'; RemoteAddress = '200::/7'; EdgeTraversalPolicy = 'Block' }
if ($rules.Count -eq 1) { $rules[0] | Set-NetFirewallRule @p } else { New-NetFirewallRule -Name $name -DisplayName 'Nestwork: your machines over Rayfish' -Group 'Nestwork' -PolicyStore PersistentStore @p | Out-Null }
}
```

To run it, open the Start menu, type `PowerShell`, choose Run as administrator, paste the script and
press Enter. Running it twice is safe. `install.ps1 -WithRayfish` adds the rule for you
([install.md, section 9](install.md#9-windows-installps1)).

To remove the rule, run this in PowerShell opened as Administrator:

```powershell
Get-NetFirewallRule -Name 'Nestwork-Mesh-In' -PolicyStore PersistentStore -ErrorAction SilentlyContinue | Where-Object { $_.Group -ceq 'Nestwork' } | Remove-NetFirewallRule
```

A block rule wins over an allow rule. If you once chose to block a program in a Windows Firewall
prompt, your machines cannot reach it even with `Nestwork-Mesh-In`. To fix it, open `wf.msc` as
Administrator, find the block rule under Inbound Rules and delete it.

### Linux

Nestwork asks `systemctl` whether ufw or firewalld is active. It cannot read their rules without
root, so the hint says "may block" and stays while the service runs. It names Rayfish's interface,
usually `rayfish0` (check with `ip -6 addr`). For ufw:

```sh
sudo ufw allow in on rayfish0
```

For firewalld:

```sh
sudo firewall-cmd --permanent --zone=trusted --add-interface=rayfish0 && sudo firewall-cmd --reload
```

### macOS

Nestwork does not check the macOS firewall, which is off by default. When it is on, choose Allow
when macOS asks whether an app may accept incoming connections. "Block all incoming connections"
also blocks your machines.

## 7. What stays

### After `ray leave`

Rayfish keeps a network's firewall rules after this machine leaves it, so a new network with the
same name would be open at once. `nestwork status` warns you:

```text
Left-over open rule for "home", a network this machine is not on.
A new network with that name would be open at once.
Remove the rule with `nestwork close <network>`.
```

Close a network before you leave it, or run `nestwork close home` after. The system info port rule
(§4) stays too; to remove it, find `in allow tcp 47318 any <network>` with `ray firewall show` and
run `ray firewall remove <rule>`.

### When you remove Nestwork

The open rules belong to Rayfish, so they stay and your machines can still reach this machine's
services. Before you remove Nestwork, run `nestwork close <network>` for each open network. Later,
`ray firewall show` lists the rules and `ray firewall remove <rule>` removes one.

The system info port rules stay too. Stop the engine first (or it adds them back), then remove each
`in allow tcp 47318 any <network>` rule.

On Windows, remove `Nestwork-Mesh-In` with the script in section 6.
