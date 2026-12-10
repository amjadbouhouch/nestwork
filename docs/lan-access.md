# Reach your machines' services (open networks)

Nestwork connects your machines like a home network. When a program runs on one machine, your
other machines can use it. For example: a web server, a file share, a game server or SSH.

This page tells you:

1. what "open" means;
2. which networks are open;
3. how to open and close a network;
4. how to see what is open;
5. how to reach a machine (names and addresses);
6. what the computer's own firewall does (Windows, Linux, macOS);
7. what stays after you leave a network or remove Nestwork.

In the examples, the network is `home`. Use the name of your network.

## 1. What "open" means

An open network is like your home Wi-Fi. The machines on it can reach the services on this
machine that listen on the network. This is also true for machines that join the network later.

The mesh uses IPv6 only. So what other machines can reach depends on the address a service
listens on:

- **`::` (all IPv6 addresses), or both `::` and `0.0.0.0`:** reachable, with every protocol and on
  every port.
- **`0.0.0.0` only (IPv4 only):** only TCP connections, and only to ports below 32768. On Linux
  and macOS, Rayfish passes them on. On Windows, Nestwork's engine passes them on, on open networks
  only (see [IPv4-only programs on Windows](#ipv4-only-programs-on-windows)).

`nestwork services` shows the address of each TCP service in the ADDRESS column (`0.0.0.0` or
`[::]`). Its MESH column says `no (IPv4 only)` for a service that listens on `0.0.0.0` only when
it is not passed on (on Linux and macOS from port 32768 up; on Windows when Nestwork's engine does
not pass it on now), and a line under the table says why and to make it also listen on `::`
(IPv6), so that it listens on both `::` and `0.0.0.0`.

### IPv4-only programs on Windows

Rayfish does not pass connections on to IPv4-only programs on Windows. Nestwork's engine does it
there instead. The engine runs in the Nestwork app and in `nestwork daemon`.

These of its rules are the ones Rayfish follows on Linux and macOS:

- TCP only;
- a program listens on `0.0.0.0` (all IPv4 addresses) on the port, and nothing listens on `::` or
  on this machine's mesh address on that port;
- the port is below 32768;
- the port is not Rayfish's mesh SSH port (from `ray firewall ssh`, 22 by default) or 30022;
- each connection goes on to the program at this machine's own IPv4 address, never `127.0.0.1`.

Nestwork adds these:

- only on networks that are open (`nestwork status` says `open` in the ACCESS column), and not
  while Rayfish is on standby;
- the engine listens only on this machine's mesh address on each open network, never on `::` or
  any other address; a closed network gets nothing;
- not a port where a program also listens on one of this machine's own IPv4 addresses (such as
  `192.168.1.4`): that program, not the one on `0.0.0.0`, would get the connections;
- Windows Firewall: your machines are treated like a Private network. A program Windows Firewall
  blocks there is not passed on (see below);
- only while the `ipv4_bridge` setting is on (see the end of this section).

The engine checks again 15 seconds after each check ends, so a change shows up after up to about
30 seconds. It reads Windows Firewall's rules and this machine's IPv4 address at most once a minute,
so a firewall rule or address change can take up to about a minute and a half.

Each connection goes on to the program at the IPv4 address Windows uses for its default route.
So the program sees the connection come from this machine's own LAN address (not from
`127.0.0.1`, and not from your other machine). Without such an address, the engine passes nothing
on. If the address goes away, new connections are closed at once.

A program that listens only on `127.0.0.1` stays private: the engine never passes it on.

When the program stops, or starts to listen on `::` too, or the network is closed, the engine stops
listening on that port at its next check and closes the connections it carried. It writes one log
line each time it starts or stops passing a port on (the port number only).

Limits: at most 64 ports (the lowest); 64 connections at once on one port, counted over all its
mesh addresses (more wait); 32 connections at once from one of your machines' mesh addresses, over
all ports (more are closed); 256 connections at once on all ports (more are closed); and a
connection that carries no data either way for an hour is closed.

While the engine passes a port on, a program that wants to listen on `::` on that port may find
it in use. Stop the program, wait up to 30 seconds (the engine lets the port go), and start it
again.

Rayfish's firewall still decides who gets in: the engine does not get around it.

**Windows Firewall.** The engine's connection to the program stays on this machine, so Windows
Firewall does not see it. The engine therefore checks Windows Firewall itself: your machines are
treated like a Private network, and a program Windows Firewall blocks there is not passed on.
A port is not passed on when, for the Private profile, Windows Firewall is on and either blocks
all incoming connections, or has an enabled inbound block rule for TCP that covers the port and
the program (a rule for every program, or for the program's path). When in doubt (a rule limited
to some addresses or interfaces, a port word Nestwork does not read, a program whose path Windows
does not show), the rule counts as blocking. Until the engine has read the rules, or when it cannot,
it passes nothing on. `nestwork services` says `no (Windows Firewall blocks this program)` for such
a port. To pass it on, remove the block rule in Windows Defender Firewall with Advanced Security
(`wf.msc`, Inbound Rules). If Windows asks whether to let Nestwork accept connections, choose
**Allow**: a block rule for Nestwork stops these connections too (section 6).

`nestwork services` shows such a port as `yes (bridged by Nestwork)` in the MESH column while the
engine passes it on. If not, the column says `no (IPv4 only)` (or the Windows Firewall text above)
and a line under the table says why: for example, no network is open, Rayfish is on standby, the
port is reserved for Rayfish's mesh SSH, no engine runs, or the engine has not checked again yet.

To turn this off, add this to `%USERPROFILE%\.nestwork\config.toml`:

```toml
[services]
ipv4_bridge = false
```

The engine reads the setting at each check, so it applies after up to about 30 seconds; you do
not have to restart it. Remove the line, or set `true`, to turn it on again. If `config.toml`
cannot be read or is not valid TOML, or the value is not `true` or `false`, the engine passes
nothing on and writes why in its log.
A service that listens only on `127.0.0.1` (localhost) stays private. Other machines cannot reach
it. To use such a service from another machine, run `nestwork forward <machine>:<port>` on that
other machine.

Nestwork adds one rule to Rayfish's firewall for each open network. The rule lets in all traffic
(every protocol, every port) from every machine on that network. Each open network has its own
rule.

A machine on a closed network can still reach this machine if it is also on an open network with
this machine.

A network made by Nestwork, or by `ray create` without `--open`, lets in only machines that a
coordinator invites or approves. Invite only your own machines. Do not open a network made with
`ray create --open`: anyone who has its id can join it.

## 2. Which networks are open

These commands open the network:

- `nestwork join` opens the network it joins.
- `nestwork invite create <network>` opens the network after it makes the invite.
- The macOS app opens the network that its setup creates or joins.

They do not open the network if a deny rule is in the way (section 3) or if opening fails. They
tell you why.

These networks stay closed until you run `nestwork open <network>`:

- a network that this machine joined with `ray join`;
- a network that you made with `ray create` and have not invited into with `nestwork invite create`;
- a join that waits for a coordinator. Nestwork tells you to run `nestwork open <network>` after the
  coordinator lets you in. `nestwork status` shows the name of the network then;
- a network that this machine was on before Nestwork v0.2.0. An upgrade opens nothing. The macOS
  app setup does not open a network that this Mac was already on. The next
  `nestwork invite create` for that network opens it.

## 3. Open and close a network

To open a network:

```sh
nestwork open home
```

To close it again:

```sh
nestwork close home
```

If this machine is on only one network, you can leave out its name.

Both commands change Rayfish's firewall. They need operator rights on Rayfish. If you do not have
them, Nestwork tells you what to do:

- macOS and Linux: run `sudo ray set-operator $USER` once.
- Windows: run `ray set-operator <your Windows user name>` once, in a terminal opened as
  Administrator.
- Mac with the Rayfish app: there is no `set-operator`. Connect the Rayfish app as this macOS
  user.

### The warning

Each time Nestwork opens a network, it prints this warning:

```text
Machines on "home" can now reach every service on this machine that listens on the network, as on a home Wi-Fi: web servers, file shares, game servers, SSH. Machines that join "home" later can too. Services that listen only on 127.0.0.1 (localhost) stay private.
Close it again with `nestwork close <network>` (network "home").
```

On Windows, one more line comes before `Close it again …`:

```text
Windows file sharing and Remote Desktop, if they are turned on, are reachable too (they ask for a password unless that was turned off).
```

If you do not want other machines to reach these Windows services, turn them off, or close the
network.

### When `open` changes nothing

- **Already open.** Nestwork prints `Already open to every machine on "home" (rule 0); nothing changed.`
- **A deny rule is in the way.** Your Rayfish firewall may have a rule that blocks some machines on
  the network. The open rule would come first, so the deny rule would stop working for those
  machines. Nestwork then lists the deny rules, changes nothing and exits with code 1. To open the
  network anyway, add `--override-deny`:

  ```sh
  nestwork open home --override-deny
  ```

  A deny rule for exactly this network (every protocol, every port, from any machine) is then
  deleted. Other deny rules stay, but no longer apply to the network's machines. Nestwork lists
  both kinds.

### What `close` does

`nestwork close` removes only the rule that `nestwork open` added. Then it reads the firewall
again and tells you what still lets the network's machines in. For example: a port you shared with
`nestwork share`, a rule the network suggested, or a Rayfish firewall that is off.

- If nothing else lets them in, it prints
  `Machines on "home" can no longer reach any service here (pings may still get through).` and
  exits with code 0.
- If mesh SSH is on and nothing else lets them in, it prints
  `Machines on "home" can now reach only mesh SSH here (and pings, if allowed).`, then a line that
  says mesh SSH stays reachable while it is on. It exits with code 0.
- The Nestwork engine's system info port rule (§4) lets in TCP 47318 (Nestwork's system answer).
  `close` leaves it and names it in a line of its own, for example
  `Machines on "home" can now reach only Nestwork's system answer (TCP 47318) here (and pings, if
  allowed).`, or `… only mesh SSH and Nestwork's system answer (TCP 47318) …`. It exits with
  code 0.
- If something else still lets them in, it lists each item and exits with code 1. For a port
  share, it gives the `nestwork unshare` command.
- If there was no open rule and nothing else lets them in, it prints
  `"home" was not open; nothing was removed.` and exits with code 0.
- If there was no open rule but something else lets them in, it prints
  `There is no open rule for "home"; nothing was removed.`, lists what lets them in and exits with
  code 1.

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
| `open (all networks)` | A rule in this machine's Rayfish firewall lets in every machine on every network. |
| `open (suggested by the network)` | The network's coordinator suggested a rule that lets everyone in, and this machine accepted it. `nestwork close` does not remove it. |
| `open (default allow)` | This machine's Rayfish firewall lets every network in by default. |
| `open (firewall off)` | This machine's Rayfish firewall is off. |
| `closed` | Machines on the network reach only the ports you share, unless they are also on an open network with this machine. |
| `?` | Nestwork could not read the Rayfish firewall. The line under the table says why. |

Under the table, `status` names the closed networks and gives the command that opens one.

`nestwork services` lists the TCP ports that listen on this machine. Its MESH column says if your
other machines can reach each port:

- `yes (open to "home")`: the port is reachable because `home` is open;
- `shared: …`: you shared this port with `nestwork share`;
- `not shared`: other machines cannot reach it;
- `no (loopback only)`: the service listens only on `127.0.0.1`;
- `no (IPv4 only)`: the service listens on `0.0.0.0` but not on `::`, and it is not passed on
  (§1);
- `yes (bridged by Nestwork)` (Windows): the service listens on `0.0.0.0` only, and Nestwork's
  engine passes it on (§1);
- `no (Windows Firewall blocks this program)` (Windows): the service listens on `0.0.0.0` only,
  and Windows Firewall blocks it on a Private network, so Nestwork's engine does not pass it on
  (§1);
- `? (IPv4 only)` (Windows): Nestwork could not ask its engine whether it passes it on.

Port 47318 on this machine's mesh addresses belongs to Nestwork: its engine answers other devices'
question about this machine's operating system there (README, "Each device's operating system"),
so `nestwork services` does not list it. A program that listens on port 47318 on `::` or
`0.0.0.0` is still listed; connections to that port over the mesh reach Nestwork's engine, not it.

### The system info port rule

Rayfish's firewall blocks incoming TCP unless a rule lets it in, so the Nestwork engine (in the
app, or `nestwork daemon`) adds one Rayfish rule per network this machine is on. Each rule lets
the machines on that network reach TCP port 47318 on this machine and nothing else:

```text
in allow tcp 47318 any <network>
```

- The engine checks at its start and then once a minute, while Rayfish is up (not on standby).
  It adds a rule only where it is missing, so a network you join gets its rule within a minute.
- A network whose rule is there gets nothing. The same rule suggested by the network counts too.
- A network named `any` never gets the rule (Rayfish shows a rule for it like a rule for every
  network).
- If a deny rule may block TCP 47318 on that network, on every network, or on another network
  that a machine on it also shares with this machine, the engine adds no rule there. Rayfish puts
  a new rule first, so the rule would override your deny rule. The engine logs this once per
  start.
- The check runs only before the rule is added. A deny rule you add later on another network does
  not override the rule for a machine that is on both networks: Rayfish matches a rule against
  every network the machine shares with this one, and the allow rule may come first. To close the
  port to that machine, add the deny rule for this rule's network too, or remove the rule.
- Adding a rule needs Rayfish operator rights. Only the installs that set up Rayfish as
  administrator give them: `install.sh --with-rayfish`, `install.ps1 -WithRayfish`, and the Mac
  app's Rayfish setup (it asks for your password). Otherwise run `sudo ray set-operator $USER`
  (Windows: `ray set-operator <user>` in an Administrator PowerShell). Without them, Rayfish
  refuses. The engine logs this once per start and tries again every 30 minutes. Another error:
  that network is tried again after 5 minutes.
- If you remove the rule with `ray firewall remove <rule>`, the engine adds it back once. If you
  remove it again, the engine leaves it out until the engine starts again. To keep the port
  closed on a network for good, add a deny rule:
  `ray firewall add in deny --protocol tcp --port 47318 --network <network>`.

The rule is not a share:

- `nestwork share 47318` and `nestwork unshare 47318` refuse the port (exit 2) and change nothing.
- `nestwork close` never removes the rule. It names it apart as letting in TCP 47318
  (Nestwork's system answer), and it is no reason for `close` to fail (§3).
- `nestwork status` shows the rule in one line under the table, for example
  `System info port (TCP 47318): open to "home"; a deny rule closes it on "work"; no rule for
  "lab".`. "open to" means an allow rule for the port (Nestwork's, or the same rule suggested by
  the network) is in Rayfish's firewall for that network. "a deny rule closes it" means the
  engine's own check found a deny rule (see above), so it adds none. "no rule" means neither: the
  engine may not run, may lack operator rights, or may have stopped adding it back. An open network
  lets the port in too, but the line looks only for the rule.

The rule stays after the engine stops, after Nestwork is uninstalled and after `ray leave` (§7):
it keeps letting in TCP 47318, and with no Nestwork engine nothing answers there.

On Windows, Windows Firewall must let the port in too. The `Nestwork-Mesh-In` rule (§6) does
this; the engine never changes Windows Firewall. Without that rule, Windows Firewall blocks the
port on a public network, and other devices show no OS for this PC (the plain computer icon).

## 5. Reach a machine

Use one of these:

- **Its name:** `<host>.<network>.ray`, for example `desktop.home.ray`. `<host>` is the machine's
  name on that network. NAME in `nestwork peers` usually shows it. Rayfish answers these names. A name points to
  the machine's mesh address.
- **Its mesh address:** an IPv6 address. On the machine that runs the service, `nestwork status`
  shows it in the ADDRESS column. In a URL, put it in square brackets:
  `http://[fd00::1:1]:8000/`. With `curl`, add `-g`.

## 6. The computer's own firewall

Rayfish's firewall is not the only firewall. The computer's own firewall can also stop your
machines. Nestwork checks it on Windows and Linux. It only reads. It never changes the firewall,
and it never runs as Administrator or root.

Nestwork does the check, and shows a hint when it finds a problem:

- after `nestwork open` opens a network;
- after `nestwork join` and `nestwork invite create`, when the network is open at the end;
- in `nestwork status`, when this machine is on a network.

When the check cannot tell, Nestwork shows nothing.

### Windows

Windows usually counts Rayfish's network as a public network. Windows Firewall then blocks most
services. Rayfish adds Windows Firewall rules only for pings and mesh SSH.

Nestwork uses one Windows Firewall rule, `Nestwork-Mesh-In`. It lets in all traffic between mesh
addresses (`200::/7`) only. It is in the group `Nestwork`.

Nestwork shows the hint when both are true:

- Windows Firewall is on for public networks;
- the `Nestwork-Mesh-In` rule is missing, or Nestwork can see that it is turned off.

The hint starts like this:

```text
Windows Firewall may block your machines: it is on for public networks (Windows usually counts Rayfish's network as public), and its Nestwork-Mesh-In rule, which lets them in, is missing or turned off.
To add the rule, run this once in PowerShell opened as Administrator:
```

Then it shows this script. The script is always the same:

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

To run it:

1. Open the Start menu and type `PowerShell`.
2. Choose **Run as administrator**.
3. Paste the whole script and press Enter.

You can run it again. It then updates the rule and does not add a second one. It stops, and
changes nothing, if a rule from another group already has the name `Nestwork-Mesh-In`.

The Windows installer adds this rule for you when you install with `install.ps1 -WithRayfish`
and Windows asks for administrator permission (the same prompt that sets up Rayfish). Without
`-WithRayfish`, or when Rayfish is already set up and no prompt is needed, the installer prints
this script for you to run; it does not change the firewall itself. Details:
[install.md, section 9](install.md#9-windows-installps1).

To remove the rule, run this in PowerShell opened as Administrator:

```powershell
Get-NetFirewallRule -Name 'Nestwork-Mesh-In' -PolicyStore PersistentStore -ErrorAction SilentlyContinue | Where-Object { $_.Group -ceq 'Nestwork' } | Remove-NetFirewallRule
```

It removes the rule only if it is in the group `Nestwork`. If there is no rule, it does nothing.

A Windows block rule wins over an allow rule. If you once chose to block a program in a Windows
Firewall prompt, Windows keeps a block rule for that program. Your machines then cannot reach that
program, even with the `Nestwork-Mesh-In` rule. To fix this, open **Windows Defender Firewall
with Advanced Security** (`wf.msc`) as Administrator. In **Inbound Rules**, find the block rule
for that program and delete it.

### Linux

Nestwork asks `systemctl` if the ufw service or the firewalld service is active. Without
`systemctl`, it checks nothing. For ufw, it also reads
`/etc/ufw/ufw.conf`: when that file says ufw is off, there is no hint. Nestwork cannot read the
firewall rules without root. So the hint says "may block", and it shows while the service is
active, also after you let the machines in.

The hint names Rayfish's network interface, usually `rayfish0`. For ufw:

```sh
sudo ufw allow in on rayfish0
```

For firewalld:

```sh
sudo firewall-cmd --permanent --zone=trusted --add-interface=rayfish0 && sudo firewall-cmd --reload
```

If Nestwork cannot find the interface, it uses `rayfish0` and adds this line:

```text
Rayfish's network interface is usually rayfish0; check the name with `ip -6 addr`.
```

### macOS

Nestwork does not check the macOS firewall. It is off by default. When it is on, it works the same
way as on Wi-Fi:

- When macOS asks if an app may accept incoming connections, choose **Allow**.
- "Block all incoming connections" also blocks your machines.

## 7. What stays

### After `ray leave`

Rayfish keeps a network's firewall rules when this machine leaves the network. A new network with
the same name gets the old rule, so it is open at once. `nestwork status` warns you:

```text
Left-over open rule for "home", a network this machine is not on.
A new network with that name would be open at once.
Remove the rule with `nestwork close <network>`.
```

`nestwork close home` works for a network this machine has left. Close a network before you leave
it, or remove the left-over rule after.

The system info port rule (§4) for that network stays too. It lets nothing in while this machine
is not on that network: Rayfish applies a network's rule only to machines that share that network
with this machine. If this machine joins a network with that name again, the rule applies again,
and lets its machines reach port 47318 only. To remove it, find it with `ray firewall show`
(`in allow tcp 47318 any <network>`) and run `ray firewall remove <rule>`.

### When you remove Nestwork

The open rules are Rayfish's rules. They stay when you remove Nestwork, so your machines can still
reach this machine's services. Before you remove Nestwork, run `nestwork close <network>` for each
open network. Later, `ray firewall show` lists the rules and `ray firewall remove <rule>` removes
one.

The system info port rules (§4) stay too; with no Nestwork engine, nothing answers on port 47318.
Stop the engine first (or it adds them back), then remove each `in allow tcp 47318 any <network>`
rule with `ray firewall remove <rule>`.

On Windows, the `Nestwork-Mesh-In` rule is a Windows Firewall rule, not a Rayfish rule. To remove
it, use the removal script in section 6.
