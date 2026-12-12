# Rayfish test, step by step

> Past record (2026-12-07), written before any Nestwork code. Rayfish v0.5.21 then became Nestwork's network base, EdgeVPN was not needed, and Nestwork's installers now set Rayfish up (`--with-rayfish`, `-WithRayfish`: [install.md](install.md)).

Step 0 of [the plan](plan.md) (§9): can Rayfish (Option A, §4.1) connect a Mac, Windows and Linux machine at home, on a phone hotspot and with no internet, and when does traffic go through n0's relays? The backup was EdgeVPN ([its guide](edgevpn-test-guide.md)). Written for Rayfish v0.5.21 (released 2026-12-06) and checked against its docs (rayfish.xyz/docs) and source at tag `v0.5.21`; "(not verified)" marks what could not be checked. About 2 hours; needs 2-3 machines with admin rights, a phone hotspot, and access to the router's internet cable.

## Before you start

- Rayfish installs a background service that keeps running. Step 15 removes it.
- An invite code is a password until used. Never post, email or chat one. Each works once and expires after 7 days (1 hour with the commands below).
- Mesh SSH (Step 6) lets an allowed machine do anything the chosen user can. Allow only your own test machines and turn it off at the end (plan §6). No work computers (plan §8).
- Rayfish has had no security audit. Its README: *"Do not rely on it for critical systems yet."*
- On Windows, run everything in an administrator PowerShell (Rayfish settings need it).

## Your machines

Network `home`, names `mac`, `linux`, `win` (`mac.home.ray` and so on). With two machines, skip the missing one. Note each login user for Step 6 (`whoami`; on Windows `$env:USERNAME`).

## Step 1: install Rayfish (on each machine)

Mac: download https://github.com/rayfish/rayfish/releases/download/v0.5.21/Rayfish-0.5.21-arm64.dmg (Apple chip) or https://github.com/rayfish/rayfish/releases/download/v0.5.21/Rayfish-0.5.21-x86_64.dmg (Intel), drag Rayfish to Applications, open it, click Connect and approve the network extension (wording varies by macOS version, not verified; else System Settings → General → Login Items & Extensions). Then Settings → Install shell command, and in a new Terminal:
```
ray --version
```
Expect `ray 0.5.21 (…)`. Use only the app on the Mac: it must not run alongside Rayfish's command-line install.

Windows: run https://github.com/rayfish/rayfish/releases/download/v0.5.21/ray-windows-x86_64.msi. Rayfish's docs say Windows files are not code-signed yet, its packaging notes say tagged releases are, so "Windows protected your PC" may appear (not verified; More info → Run anyway, for this file only). Open Rayfish from the Start menu, then in a new administrator PowerShell:
```
ray up
ray --version
```
There is no MSI for Windows on ARM; this guide does not cover Rayfish's ARM script install.

Linux:
```
curl -fsSL https://rayfish.xyz/install.sh | RAY_VERSION=v0.5.21 sh
sudo ray up
ray --version
```
`sudo ray up` prints `granted operator access to '<you>'`, so later commands need no `sudo`.

## Step 2: create the network (on the Mac only)

```
ray create --name home --hostname mac
```
Prints `✓ created home` and `address <long address> · <short id>` (IPv6, starting with `2`, for example `2c0:fecd:…`). Ignore the suggested `ray join` line. (No Mac: run it on Linux with `--hostname linux`.) The creator is the coordinator, which admits new machines; Step 9 adds Linux as a second.

## Step 3: invite the others with one-time codes

On the Mac, one code per machine:
```
ray invite home create --expires 1h
```
Rayfish's docs write `ray invite home --expires 1h`, but its command definition puts `--expires` under `create`. Plain `ray invite home` gives a 7-day code. Move each code by USB stick, AirDrop or a password manager, not email or chat.

On Linux:
```
ray join <invite-code> --name home --hostname linux
```

On Windows:
```
ray join <invite-code> --name home --hostname win
```

`--name home` gives every machine the same `.home.ray` names. Run the same `ray join` on Linux again: it must be refused (note the error text; "already a member" also passes). Used codes show in:
```
ray invite home list
```

## Step 4: ping each machine by name

Rayfish connects on demand, so the first ping can take seconds.
```
ray ping linux
```
Pass: `✓ pong from linux… seq=0 rtt=12ms  selected=direct …`. Fail: `✗ no reply from linux … (no live connection)`.

System ping by Magic DNS name (IPv6). Mac:
```
ping6 -c 4 linux.home.ray
```
Linux:
```
ping -c 4 mac.home.ray
```
Windows (Rayfish adds its own firewall rule for ping):
```
ping mac.home.ray
```
Try every pair in both directions.

## Step 5: direct or relayed? (use this in every later test)

When no direct path exists, traffic goes, still encrypted, through a relay, by default n0's (plan §4.1, §10). For every later test, note `D` or `R` from `ray ping` on both sides:

1. `ray ping <name>`: lines end `selected=direct …` or `selected=relay …`.
2. `ray status`: the via column says `direct` or `relay`; `idle` means no traffic yet.
3. `ray netcheck`: home relay and its speed, public addresses, and UDP ("UDP: no" makes direct links unlikely).

## Step 6: open a terminal over mesh SSH

Rayfish's own SSH server needs no passwords or keys. Each machine says which peer may log in as which user.

### 6a. Turn it on and allow access (on each machine that accepts terminals)

Linux:
```
ray ssh on
ray ssh allow home mac -u <linux-user>
ray ssh allow home win -u <linux-user>
ray ssh show
```

Windows (peers get PowerShell as that user):
```
ray ssh on
ray ssh allow home mac -u $env:USERNAME
ray ssh allow home linux -u $env:USERNAME
ray ssh show
```
Rayfish refuses administrator accounts unless named like this, and then the remote terminal has administrator power. A standard local user is stricter. Microsoft-account sign-ins as the target user: not verified; a local account is safe.

Mac: app Settings → Mesh SSH on → Add access rule (network `home`, peer `linux`, then `win`, your Mac user), and approve Rayfish in Login Items & Extensions (sessions run in a helper). `ray ssh …` in Terminal should also work (not verified on the app).

### 6b. Connect (from another machine)

Standard `ssh` (built into Mac, Linux, Windows 10/11), here Mac to Windows, Windows to Linux, Linux to Mac:
```
ssh <windows-user>@win.home.ray
```
```
ssh <linux-user>@linux.home.ray
```
```
ssh <mac-user>@mac.home.ray
```
Answer `yes` to the first-time host question. Pass: a prompt with no password question (Windows: `PS C:\Users\…>`); check `whoami`, then `exit`. A password question means a setup problem (Troubleshooting).

6c. From the Mac, `ssh root@linux.home.ray` (a user not allowed) must be refused.

6d (optional): `sftp <linux-user>@linux.home.ray`, `ls`, `exit`, which Nestwork's file tree would use. A Windows target needs Windows' OpenSSH SFTP helper.

## Step 7: open a web page by port

Reaching a service by port (plan §3.4). From Rayfish's source:
- Its firewall blocks all incoming traffic except ping by default; open ports with `ray firewall add`.
- Addresses are IPv6. IPv4-only programs are reached through the IPv4 bridge, which exists only on Mac and Linux (ports below 32768). On Windows the program must listen on IPv6.
- A program on `127.0.0.1` only is never reachable. `--expose` exists only in `ray rootless` (a special Linux mode), so the workaround is an SSH tunnel (7d).

### 7a. Linux: open port 8000 in Rayfish's firewall
```
ray firewall add in allow -p tcp -P 8000 --network home
ray firewall show
```
Note the rule's index for cleanup.

### 7b. Normal case: page listening on IPv6 (Linux)
```
mkdir -p ~/rayfish-test/web && cd ~/rayfish-test/web
echo '<h1>Hello from Linux over Rayfish</h1>' > index.html
python3 -m http.server 8000 --bind ::
```
Mac:
```
curl http://linux.home.ray:8000
```
Windows:
```
curl.exe http://linux.home.ray:8000
```
Both print `<h1>Hello from Linux over Rayfish</h1>`. Browsers and `.ray` names: not verified; if only the browser fails, note "browser ✗" and count a pass.

### 7c. IPv4 bridge case: page listening on IPv4 only
```
python3 -m http.server 8000 --bind 0.0.0.0
```
Repeat the `curl`: it still works through the bridge (on by default on Mac and Linux).

Windows has no bridge. Open port 8000 in Rayfish's firewall and in Windows' firewall on Rayfish's card only (`rayfish`; see `Get-NetAdapter`):
```
ray firewall add in allow -p tcp -P 8000 --network home
New-NetFirewallRule -DisplayName "Rayfish test - web 8000" -Direction Inbound -Protocol TCP -LocalPort 8000 -InterfaceAlias rayfish -Action Allow
```
An IPv4-only page in PowerShell (no Python on Windows by default):
```
$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Any,8000); $l.Start(); while($true){$c=$l.AcceptTcpClient();$s=$c.GetStream();$b=New-Object byte[] 4096;[void]$s.Read($b,0,4096);$t="<h1>Hello from Windows</h1>";$r=[Text.Encoding]::ASCII.GetBytes("HTTP/1.0 200 OK`r`nContent-Type: text/html`r`nContent-Length: $($t.Length)`r`nConnection: close`r`n`r`n$t");$s.Write($r,0,$r.Length);$c.Close()}
```
From the Mac, `curl --max-time 10 http://win.home.ray:8000` must fail: IPv4-only on Windows is unreachable (plan §3.4, "Gotcha 2"). Close that window (Ctrl+C may not stop it) and start the page on IPv6 + IPv4 in a new one:
```
$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::IPv6Any,8000); $l.Server.DualMode=$true; $l.Start(); while($true){$c=$l.AcceptTcpClient();$s=$c.GetStream();$b=New-Object byte[] 4096;[void]$s.Read($b,0,4096);$t="<h1>Hello from Windows</h1>";$r=[Text.Encoding]::ASCII.GetBytes("HTTP/1.0 200 OK`r`nContent-Type: text/html`r`nContent-Length: $($t.Length)`r`nConnection: close`r`n`r`n$t");$s.Write($r,0,$r.Length);$c.Close()}
```
The same `curl` now prints `<h1>Hello from Windows</h1>`.

### 7d. "This machine only" page (localhost) and the SSH-tunnel workaround
```
python3 -m http.server 8001 --bind 127.0.0.1
```
From the Mac, `curl --max-time 10 http://linux.home.ray:8001` fails, even with the port open. Through mesh SSH (Step 6 on Linux), on the Mac:
```
ssh -N -L 9001:localhost:8001 <linux-user>@linux.home.ray
```
and in a second window:
```
curl http://localhost:9001
```
shows the Linux folder listing.

Plan §3.4 assumed `--expose` would share a localhost-only port. In v0.5.21 it belongs only to `ray rootless` (Linux, no admin rights, no normal network card), which is not part of the normal install, so it is not tested. Whether a rootless instance can run beside the normal service: not verified.

## Step 8: remove one machine and check it can no longer connect

Only a plain member can be removed, so do this before Step 9. For a coordinator Rayfish's source says: *"is a coordinator (holds the network key); kicking can't remove its access."*

1. On the Mac:
   ```
   ray kick home win
   ```
2. On the Mac and Linux, `win` is gone from:
   ```
   ray status
   ```
3. On Windows, the `home` network is gone (Rayfish deletes it from the removed machine's settings) and neither ping answers:
   ```
   ray status
   ray ping mac
   ping mac.home.ray
   ```
4. `ssh <windows-user>@win.home.ray` from the Mac fails: the name no longer resolves.
5. Let Windows back in with a new code (`ray invite home create --expires 1h`, then `ray join <new-code> --name home --hostname win`) and repeat Step 6a's `ray ssh allow` lines for `win`. A removed machine can also ask to rejoin; requests wait in `ray requests home` on the Mac. Approve nothing you don't recognise.

## Step 9: make Linux the second coordinator

A co-coordinator holds the network key and can admit machines, so the network does not depend on the Mac (plan §4.1, B5). The plan's choice (option A): exactly two coordinators, Mac and Linux; Windows stays a removable member.
```
ray admin home add linux
ray admin home list
```
The list shows `mac` and `linux` (`pending` until Linux connects), not `win`. Then:
```
ray kick home linux
```
It is refused ("… is a coordinator …"). v0.5.21 cannot take the key back (`ray admin` has only `add`, `cancel`, `list`): a coordinator can never be removed, and a lost or stolen one means destroying the network and making a new one. Hence two trusted machines only.

## Step 10: turn one machine off

1. Turn off the Mac, or Disconnect and Quit in Rayfish's menu bar icon.
2. Linux and Windows still reach each other (Step 4, `ray status`): no machine is "the server".
3. Linux can still admit machines (`<id>` from the list):
   ```
   ray invite home create --expires 1h
   ray invite home list
   ray invite home revoke <id>
   ```
4. Back on, with Connect, the Mac rejoins within a minute or two.

## Step 11: phone hotspot (the most important test)

Move one laptop to the phone's hotspot without restarting anything (Rayfish follows network changes). On it:
```
ray netcheck
```
Note the home relay and UDP. After a minute, `ray ping` both ways and note the result and `D`/`R`. On phone networks `relay` is likely; that is what n0's relays are for (plan B1, L9). A failure is still a useful result.

11b: back on home Wi-Fi, `ray ping` should recover by itself within 1-2 minutes, ideally `direct`.

11c (optional): one SSH connection (6b) and one `curl` (7b) over the hotspot.

## Step 12: same Wi-Fi, no internet

Unplug the router's internet cable (Wi-Fi stays on) and `ray ping <other>` between two machines on it. Rayfish's mDNS discovery opens windows every 5 minutes on the clock (:00, :05, :10…), so wait up to 10 minutes; the real delay with no internet is not verified. `R` can't happen: no internet, no relay. A pass solves limit L1 for Rayfish.

## Step 13: see and change relay and discovery settings

Which outside servers Rayfish uses (plan §4.1, §10):
```
ray config get relay
ray config get discovery-dns
ray config get mdns
ray netcheck
```
Empty `relay` means n0's relays. Empty `discovery-dns` means n0's lookup server (`dns.iroh.link`) plus the BitTorrent public DHT. `mdns on` finds machines on the same Wi-Fi.

From Rayfish's config code:
| Setting | Value | Effect |
|---|---|---|
| `relay` | `rayfish` | Adds the Rayfish author's relay (`relay.iroh.rayfish.xyz`); n0's stay as fallback |
| `relay` | `rayfish --replace` or `<url> --replace` | Uses only that relay; n0's are dropped. If it is down, relayed links are cut |
| `relay` | `n0` or `ray config unset relay` | Back to n0's relays |
| `discovery-dns` | `rayfish` / `<url>` | Adds that lookup server |
| `discovery-dns` | `<value> --replace` | Uses only that server and turns off the BitTorrent DHT |
| `mdns` | `on` / `off` | Same-Wi-Fi discovery (`ray mdns on` / `ray mdns off`, takes effect at once) |

v0.5.21 has no "relays off": only relay addresses or the presets above are accepted, and only Rayfish's tests disable relays.

Optional, on every machine:
```
ray config set relay rayfish --replace
```
then restart Rayfish (Linux `sudo ray restart`; Windows `ray restart`; Mac app Disconnect then Connect, and if `ray netcheck` still shows n0, quit and reopen; not verified). `ray netcheck` should show `relay.iroh.rayfish.xyz`. Undo on every machine and restart again:
```
ray config unset relay
```

## Step 14: safety notes (plan §6)

- `ray ssh show` everywhere: only your test machines, each with a named user. `ray ssh off` when not testing (Mac: Settings → Mesh SSH).
- Revoke unused invites: `ray invite home list`, `ray invite home revoke <id>`.
- Coordinators hold the network key and can't be removed (Step 9): only two, fully trusted.
- Check `ray firewall show` and remove test rules (Step 15).
- While relayed, n0 sees which machines talk and when, not what they say.

## Step 15: clean up and uninstall (on each machine)

### 15a. Remove test settings
Linux:
```
ray ssh off
ray firewall show
ray firewall remove <index>
```
Also remove the Troubleshooting UFW rule if added (`sudo ufw delete allow in on rayfish0 to any port 8000 proto tcp`) and any mesh SSH UFW rule (`sudo ufw status numbered` shows `rayfish0` and port `30022`; `sudo ufw delete <number>`).

Windows:
```
ray ssh off
ray firewall show
ray firewall remove <index>
Remove-NetFirewallRule -DisplayName "Rayfish test - web 8000"
```

Mac: turn off Mesh SSH and remove added Firewall rules in Settings. Everywhere you used `ssh`: `ssh-keygen -R win.home.ray`, `ssh-keygen -R linux.home.ray`, `ssh-keygen -R mac.home.ray`.

### 15b. Leave and destroy the test network
Plain member first, then coordinators.

1. Windows (`ray nuke` refuses a member: `only the coordinator can nuke a network`):
   ```
   ray leave home
   ```
2. Linux prints `left network 'home'; other coordinators keep it running`:
   ```
   ray nuke home --force
   ```
3. Mac, the last coordinator, destroys the network:
   ```
   ray nuke home --force
   ```

### 15c. Uninstall

Linux:
```
sudo ray stop
sudo ray uninstall
sudo rm -f /usr/local/bin/ray
sudo rm -rf /etc/rayfish /var/lib/rayfish /var/log/rayfish
sudo groupdel rayfish
rm -rf ~/rayfish-test
ls /etc/NetworkManager/conf.d/rayfish-dns.conf
```
The last line should say `No such file or directory`; otherwise `sudo rm` it and restart. `groupdel` may say the group doesn't exist.

Windows: tray icon → Disconnect and Quit; Settings → Apps → Installed apps → Rayfish → Uninstall. The uninstaller leaves Rayfish's firewall rules (ping, SSH) and `C:\ProgramData\rayfish`, which holds the machine's Rayfish identity key:
```
Get-NetFirewallRule -Group Rayfish | Remove-NetFirewallRule
Remove-Item -Recurse -Force C:\ProgramData\rayfish
```

Mac: Disconnect and Quit, drag Rayfish to the Trash and empty it. macOS should remove the network extension, VPN entry and login helper; remove any Rayfish leftovers in System Settings → VPN and → General → Login Items & Extensions (not verified). Delete the lines from `# Rayfish command` to `# End Rayfish command` in `~/.zshrc` (`open -e ~/.zshrc`).

Delete any saved invite codes.

## What the results mean (plan §4.4)

Rule: A (Rayfish) if it passes on all three systems and n0's relays are acceptable as an encrypted fallback (or replaced later); else B (EdgeVPN) if it passes, Windows included; if both fail, fix one, or C.

- Steps 3-8 and 10 pass everywhere: Rule 1, A, if §10's relay question is "yes".
- Hotspot works only with `R`: decide §10 (accept n0, replace with an own or Rayfish relay via Step 13, or count it as a fail). Fails even with relays: compare with EdgeVPN; A may still hold if home networks matter most.
- Windows fails install, join or SSH: Rule 2, B if EdgeVPN passes on Windows.
- 7c Windows IPv4 fail is expected (no bridge): Nestwork must make Windows services listen on IPv6 or tunnel them (§3.4).
- 7d localhost fail is expected: Nestwork shares localhost ports through SSH tunnels, not `--expose` (§3.4).
- Step 9's unkickable coordinator is a real design limit, already decided (option A): two trusted coordinators, all others removable; a lost coordinator means a new network.
- Step 12 passing solves L1.

## Troubleshooting

| You see | Fix |
|---|---|
| `ray: command not found` | Mac: new Terminal after Install shell command. Windows: new PowerShell. Linux: `export PATH="/usr/local/bin:$PATH"`. |
| `rayfish daemon is not running` | Linux: `sudo ray up`. Windows: open Rayfish, then `ray up` as administrator. Mac: open Rayfish, click Connect. |
| Permission error | Windows: Run as administrator. Linux: `sudo ray up` again (it grants your user access). |
| `ray ping` works, `ping …home.ray` says unknown host | Magic DNS is off there: `ray config get dns` should say `partial` or `on`. Mac: `ping6`, not `ping`. |
| SSH asks for a password | The target hasn't allowed you (the prompt is the system's own SSH server): check `ray ssh show`, `ray ssh on` and the `-u` user there. |
| SSH to Linux hangs | Linux firewall. Rayfish adds its own UFW rule; with firewalld/nftables it prints the command to run (`ray logs --since 10m`). |
| Ping works, `curl` hangs | 1) `ray firewall add in allow -p tcp -P 8000 --network home` on the server; test with `ray firewall test <client> tcp:8000`. 2) Ubuntu: `sudo ufw allow in on rayfish0 to any port 8000 proto tcp`. 3) Windows: Step 7c's `New-NetFirewallRule`. |
| Browser fails, `curl` works | Browser DNS with IPv6-only names (not verified); try another browser. |
| A machine stays `offline` in `ray status` | `ray ping <name>` reconnects; wait a minute; `ray netcheck` on both sides. |
| `ray join` waits or says pending | Code used or expired, or no coordinator online. Make a fresh code. |

Still stuck: the last ~20 lines of `ray logs --since 10m`, with any invite code removed.

## Sources

All checked at Rayfish tag v0.5.21 (commit `26b7703`, 2026-12-06):
- README: install per system, Windows mesh SSH (`ray ssh allow <network> <peer> -u <windows-user>`), rootless mode: https://github.com/rayfish/rayfish/blob/v0.5.21/README.md
- Official docs (full text: https://rayfish.xyz/llms-full.txt): [Getting Started](https://rayfish.xyz/docs/02-getting-started) (install, create, invite, join, who can run `ray`, Windows), [Magic DNS](https://rayfish.xyz/docs/04-magic-dns), [Local Device Firewall](https://rayfish.xyz/docs/08-local-device-firewall), [Mesh SSH](https://rayfish.xyz/docs/09-mesh-ssh), [Configuration](https://rayfish.xyz/docs/12-configuration) (`relay`, `discovery-dns`, IPv4-only services), [Membership](https://rayfish.xyz/docs/14-membership), [Network Lifecycle](https://rayfish.xyz/docs/15-network-lifecycle) (kick refused for coordinators), [Transport](https://rayfish.xyz/docs/21-transport) (relays), [Peer Discovery](https://rayfish.xyz/docs/24-peer-discovery)
- CLI definition (every command and flag above): `src/cli/args.rs`; ping output (`selected=direct|relay`): `src/cli/connect.rs`; status `via` column: `src/cli/status.rs`
- Settings keys: `ray-proto/src/settings.rs`; relay/discovery presets and `--replace`: `src/config/schema.rs`, `src/config/settings.rs`; relays never disabled outside tests: `src/transport.rs`
- Firewall default (inbound TCP/UDP denied, ping allowed): `src/firewall.rs`; IPv4 bridge (Linux/macOS, TCP < 32768, not `127.0.0.1`): `src/v4bridge.rs`, CHANGELOG
- Kick refused for coordinators: `src/daemon/mesh/runtime.rs`; `ray admin` actions: `src/cli/args.rs` (`AdminAction`)
- Windows: ICMPv6 rule `src/tun/windows_firewall.rs`, SSH rule `src/ssh_windows/host_firewall.rs` (both in firewall group `Rayfish`), S4U logon and PowerShell `src/ssh_windows/login.rs`, MSI `wix/main.wxs`, settings folder `C:\ProgramData\rayfish` `src/config/paths.rs`
- Linux: install script `install.sh` (`RAY_VERSION`), uninstall `src/cli/update.rs`, folders `src/config/paths.rs`, `src/logdir.rs`, `rayfish` group `src/cli/service.rs`, UFW rule for SSH `src/hostfw.rs`, NetworkManager drop-in `src/dns/config/linux_backend.rs`
- Mac: app and helper `macos/README.md`, Install shell command `macos/Rayfish/App/ShellCommandInstaller.swift`
- Release files: https://github.com/rayfish/rayfish/releases/tag/v0.5.21
