# Rayfish Test — Step by Step

> **Goal:** before building anything, find out whether Rayfish can be the network base of Nestwork: connect my Mac, Windows and Linux machines, at home, on a phone hotspot and with no internet, and learn when traffic goes through n0's relays.
> This is step 0 of [my plan](plan.md) (§9). Rayfish is Option A, the leading candidate (§4.1). The backup is EdgeVPN ([its guide](edgevpn-test-guide.md)).
> **Time:** about 2 hours. **Needs:** 2–3 machines, the admin password on each, a phone with a hotspot, access to your router's internet cable.
> Written 2026-12-07 for Rayfish **v0.5.21** (released 2026-12-06). Every command was checked against Rayfish's own docs (rayfish.xyz/docs) and its source code at tag `v0.5.21`. Steps that could not be checked are marked **(not verified)**.

---

## Before you start — read this

- **This installs real software.** Unlike the EdgeVPN test, Rayfish installs a background service that keeps running after you close the window. Step 15 removes all of it.
- **An invite code is a password.** In Step 3 you create one-time *invite codes*. Until it is used, anyone who has a code can join your network. Don't post, email or chat them. Each code works once and expires after 7 days. The commands below make them expire after 1 hour.
- **Mesh SSH means full access.** In Step 6 you let your own machines open a terminal on each other. A machine with that access can do anything the chosen user account can do. Allow only your own test machines, and turn it off at the end (plan §6).
- **Don't use a work computer** (plan §8).
- **Rayfish is young and has not had a security audit.** Its README says: *"Do not rely on it for critical systems yet."* Test it, but don't keep important files on the test machines reachable through it yet.

**How to open a terminal:**
- **Mac:** press ⌘ Space, type **Terminal**, press Enter.
- **Linux:** usually Ctrl+Alt+T.
- **Windows:** Start menu → type **PowerShell** → right-click **Windows PowerShell** → **Run as administrator** → Yes. *Every Windows command in this guide goes in this administrator window.* Changing Rayfish settings on Windows needs an administrator.

**How to run a command:** copy everything in a grey box, paste it into the terminal, press Enter. Wait until it finishes before the next box. When a box has text in `<angle brackets>`, replace it, brackets included, with your own value.

**When asked for a password** (Mac/Linux, after `sudo`): type your login password. Nothing shows while you type. That's normal.

---

## Your machines

Each machine gets a short name on the test network. Use exactly these in the steps below. The network is called `home`, so the full names end in `.home.ray`. Only two machines? Skip the missing one.

| Machine (your name for it) | System | Rayfish name | Full name (Magic DNS) |
|---|---|---|---|
| ________________ | Mac | `mac` | `mac.home.ray` |
| ________________ | Linux | `linux` | `linux.home.ray` |
| ________________ | Windows | `win` | `win.home.ray` |

Also write down each machine's **login user name**; you need it in Step 6:
- Mac / Linux: run `whoami`. → Mac: ________ Linux: ________
- Windows: run `$env:USERNAME`. → Windows: ________

---

## Step 1 — Install Rayfish (on each machine)

### Mac — the signed app
1. Download the file for your Mac:
   - Apple chip (M1, M2…): https://github.com/rayfish/rayfish/releases/download/v0.5.21/Rayfish-0.5.21-arm64.dmg
   - Intel: https://github.com/rayfish/rayfish/releases/download/v0.5.21/Rayfish-0.5.21-x86_64.dmg
   (Not sure? Apple menu → About This Mac → "Chip" means Apple, "Processor … Intel" means Intel.)
2. Open the downloaded file and drag **Rayfish** into **Applications**.
3. Open Rayfish from Applications and click **Connect**.
4. macOS asks to allow a network extension. Approve it. The exact window and wording come from macOS and may differ on your version **(not verified)**. If nothing appears, look in System Settings → General → Login Items & Extensions.
5. In the Rayfish window, open the **Settings** page and click **Install shell command**.
6. **Close Terminal and open a new one** (the command only works in new windows), then run:
   ```
   ray --version
   ```
✅ It prints `ray 0.5.21 (…)`.

*Note:* the Mac app and Rayfish's command-line install must not run at the same time. Use only the app on the Mac.

### Windows — the installer (MSI)
1. Download: https://github.com/rayfish/rayfish/releases/download/v0.5.21/ray-windows-x86_64.msi
2. Double-click it and follow the installer. If Windows shows "Windows protected your PC", click **More info** → **Run anyway**, but only for this file from the link above. Rayfish's docs say the Windows files are not code-signed yet, while its packaging notes say tagged releases are signed, so you may or may not see this warning **(not verified)**.
3. Open **Rayfish** from the Start menu. A Rayfish icon appears in the notification area (bottom right).
4. Open a **new** administrator PowerShell (see above) and run:
   ```
   ray up
   ray --version
   ```
✅ The last line prints `ray 0.5.21 (…)`.
*Windows on an ARM processor (e.g. Snapdragon)?* There is no MSI for ARM. Stop here on that machine and tell me. Rayfish has a script install for ARM, but this guide doesn't cover it.

### Linux — the install script
```
curl -fsSL https://rayfish.xyz/install.sh | RAY_VERSION=v0.5.21 sh
sudo ray up
ray --version
```
✅ The last line prints `ray 0.5.21 (…)`. `sudo ray up` also says `granted operator access to '<you>'`, which means the next commands work without `sudo`.
If you see `curl: command not found` (or `curl: not found`): run `sudo apt install curl` (Ubuntu/Debian) or `sudo dnf install curl` (Fedora), then try again.

---

## Step 2 — Create the network (on the Mac only)

```
ray create --name home --hostname mac
```
✅ It prints `✓ created home`, then a line `address <long address> · <short id>`. The address starts with `2` and has colons, e.g. `2c0:fecd:…` (each machine's is different). Below that it suggests a `ray join …` line; ignore it, Step 3 uses one-time codes instead.

(No Mac? Do this on Linux with `--hostname linux` instead, and in the later steps run the "Mac" commands on Linux.)

The machine that creates the network is its **coordinator**: the one that lets new machines in. Step 9 gives that role to one more machine (Linux), so there are two.

---

## Step 3 — Invite the others with one-time codes

For **each** other machine, do this pair:

**On the Mac**, make one code per machine:
```
ray invite home create --expires 1h
```
*Why `create`:* Rayfish's docs write `ray invite home --expires 1h`, but in its command definition `--expires` belongs to the `create` action, so this guide spells it out. Plain `ray invite home` also works and makes a code that expires in 7 days.
✅ It prints a long invite code. Copy it to that one machine (USB stick, AirDrop or a password manager's secure note, not email or chat).

**On Linux**, paste the code in place of `<invite-code>`:
```
ray join <invite-code> --name home --hostname linux
```

**On Windows** (administrator PowerShell):
```
ray join <invite-code> --name home --hostname win
```

✅ Each join ends without an error. `--name home` makes sure every machine uses the same `.home.ray` names.

**Check the code works only once:** run the **same** `ray join …` line again on Linux.
- ✅ It is refused (the code is "burned"). Note the error text in the results table. If it says you are already a member instead, that is also fine: it didn't let anyone new in.

On the Mac, see which codes were used:
```
ray invite home list
```

---

## Step 4 — Ping each machine by name

Rayfish connects only when there is traffic, so the first ping can take a few seconds.

**Rayfish's own ping** (all three systems, same command). Example: reach Linux:
```
ray ping linux
```
✅ Lines like `✓ pong from linux… seq=0 rtt=12ms  selected=direct …`.
❌ `✗ no reply from linux … (no live connection)`.

**The system's own ping**, using the full Magic DNS name. Rayfish addresses are the newer type (IPv6), so the command differs per system:
- Mac (example: reach Linux):
  ```
  ping6 -c 4 linux.home.ray
  ```
- Linux:
  ```
  ping -c 4 mac.home.ray
  ```
- Windows:
  ```
  ping mac.home.ray
  ```
✅ Replies from a long address that starts with `2` and has colons (e.g. `2c0:fecd:…`). On Windows, Rayfish adds its own firewall rule so ping works. No manual rule is needed.

Try every pair, both directions. Note each result in the table.

---

## Step 5 — Direct or relayed? (use this in every later test)

Rayfish connects machines **directly** when it can. When it can't, the traffic goes, still encrypted, through a **relay server**, run by default by the company n0 (plan §4.1, §10). This is the most important thing to record.

Three ways to see it, on any machine:

1. **`ray ping <name>`**: each line ends with `selected=direct …` or `selected=relay …`.
2. **`ray status`**: each machine's row has a **via** column: `direct` or `relay`. A machine shown as `idle` simply has no traffic right now. Ping it first, then run `ray status` again.
3. **`ray netcheck`**: shows this machine's own network: its **home relay** (which relay it would use, and how fast), its public addresses, and whether **UDP** works. "UDP: no" means direct links are unlikely here.

**For each test from now on, write `D` (direct) or `R` (relay) in the results table**, using `ray ping` from both sides.

---

## Step 6 — Open a terminal over mesh SSH

Rayfish has a built-in SSH server: one machine opens a terminal on another with no passwords or keys. You turn it on per machine and say **which machine** may log in **as which user**.

### 6a. Turn it on and allow access (on each machine that should accept terminals)

**Linux** (example: let `mac` and `win` in as your Linux user):
```
ray ssh on
ray ssh allow home mac -u <linux-user>
ray ssh allow home win -u <linux-user>
ray ssh show
```

**Windows** (example: let `mac` and `linux` in as your Windows user; this opens **PowerShell** as that user):
```
ray ssh on
ray ssh allow home mac -u $env:USERNAME
ray ssh allow home linux -u $env:USERNAME
ray ssh show
```
*About the Windows user:* Rayfish refuses administrator accounts unless you name them like this. If your Windows user is an administrator (most home PCs), the remote terminal gets administrator power. For a stricter test, create a standard (non-admin) local Windows user and name that one instead. Microsoft-account sign-ins: whether they work as the target user is **(not verified)**; a plain local account is the safe choice.

**Mac:** in the Rayfish app, open **Settings**, turn on **Mesh SSH**, click **Add access rule**, pick network `home`, peer `linux` (then again for `win`), and your Mac user. When macOS asks, approve Rayfish in **Login Items & Extensions**: the app runs SSH sessions in a small helper. (The `ray ssh …` commands above should also work in the Mac Terminal **(not verified on the app)**.)

### 6b. Connect (from another machine)

Any of the three systems, with the standard `ssh` command (built into Mac, Linux and Windows 10/11). Examples:
- From the Mac to Windows:
  ```
  ssh <windows-user>@win.home.ray
  ```
- From Windows to Linux:
  ```
  ssh <linux-user>@linux.home.ray
  ```
- From Linux to the Mac:
  ```
  ssh <mac-user>@mac.home.ray
  ```
The first time, it asks `Are you sure you want to continue connecting (yes/no…)?`: type `yes`.
✅ You get a prompt on the other machine **without being asked for a password**. On Windows it is a PowerShell prompt (`PS C:\Users\…>`). Type `whoami` to see which user you are, then `exit`.
❌ It asks for a password → see **Troubleshooting**.

**6c. Check that access is limited:** from the Mac, try a user you did **not** allow, e.g. `ssh root@linux.home.ray`.
- ✅ Refused.

**6d (optional) — files:** `sftp <linux-user>@linux.home.ray`, then `ls`, then `exit`. This is what Nestwork's file tree would use. (A Windows target needs Windows' OpenSSH SFTP helper installed.)

---

## Step 7 — Open a web page by port

This checks what you want later: reaching a web app or database on another machine **by port** (plan §3.4). Three facts from Rayfish's source shape this test:
- **Rayfish's own firewall blocks all incoming connections by default**, except ping. Each port you want to reach must be opened with `ray firewall add`.
- **Rayfish addresses are IPv6.** A program that listens only on the older IPv4 type is reached through Rayfish's **IPv4 bridge**, which exists **only on Mac and Linux** (ports below 32768). On Windows the program must listen on IPv6.
- **A program that listens only on "this machine" (`127.0.0.1`) is never reachable over the network.** Rayfish's `--expose` fix exists only in a special Linux mode (`ray rootless`), not in the normal install. The normal-install workaround is an SSH tunnel (7d).

### 7a. Linux: open port 8000 in Rayfish's firewall
On **Linux**:
```
ray firewall add in allow -p tcp -P 8000 --network home
ray firewall show
```
✅ The list shows a rule allowing tcp port 8000. Write down its number (index) for clean-up.

### 7b. Normal case: page listening on IPv6 (Linux)
On **Linux**, in a new terminal window:
```
mkdir -p ~/rayfish-test/web && cd ~/rayfish-test/web
echo '<h1>Hello from Linux over Rayfish</h1>' > index.html
python3 -m http.server 8000 --bind ::
```
On the **Mac**:
```
curl http://linux.home.ray:8000
```
On **Windows**:
```
curl.exe http://linux.home.ray:8000
```
✅ Both print `<h1>Hello from Linux over Rayfish</h1>`. Also try **http://linux.home.ray:8000** in a browser. Whether every browser looks up `.ray` names correctly is **(not verified)**; if the browser fails but `curl` works, note "browser ✗" and count the test as passed.
Stop the page: in the Linux window press **Ctrl+C**.

### 7c. IPv4 bridge case: page listening on IPv4 only
**Linux** (same folder):
```
python3 -m http.server 8000 --bind 0.0.0.0
```
Repeat the `curl` from the Mac and Windows.
✅ It still works: that is the IPv4 bridge (on by default on Mac and Linux). Ctrl+C to stop.

**Windows** (no bridge on Windows). First open port 8000 in Rayfish's firewall and in Windows' firewall, only on Rayfish's network card (on Windows it is called `rayfish`; check with `Get-NetAdapter`):
```
ray firewall add in allow -p tcp -P 8000 --network home
New-NetFirewallRule -DisplayName "Rayfish test - web 8000" -Direction Inbound -Protocol TCP -LocalPort 8000 -InterfaceAlias rayfish -Action Allow
```
Then start a tiny IPv4-only web page (Windows has no Python by default, so this uses PowerShell):
```
$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Any,8000); $l.Start(); while($true){$c=$l.AcceptTcpClient();$s=$c.GetStream();$b=New-Object byte[] 4096;[void]$s.Read($b,0,4096);$t="<h1>Hello from Windows</h1>";$r=[Text.Encoding]::ASCII.GetBytes("HTTP/1.0 200 OK`r`nContent-Type: text/html`r`nContent-Length: $($t.Length)`r`nConnection: close`r`n`r`n$t");$s.Write($r,0,$r.Length);$c.Close()}
```
From the Mac: `curl --max-time 10 http://win.home.ray:8000`
- Expected ❌ (timeout or refused): an IPv4-only program on Windows is not reachable. This confirms plan §3.4, "Gotcha 2".

Close this PowerShell window (Ctrl+C may not stop it), open a new administrator one, and start the same page on **IPv6 + IPv4** instead:
```
$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::IPv6Any,8000); $l.Server.DualMode=$true; $l.Start(); while($true){$c=$l.AcceptTcpClient();$s=$c.GetStream();$b=New-Object byte[] 4096;[void]$s.Read($b,0,4096);$t="<h1>Hello from Windows</h1>";$r=[Text.Encoding]::ASCII.GetBytes("HTTP/1.0 200 OK`r`nContent-Type: text/html`r`nContent-Length: $($t.Length)`r`nConnection: close`r`n`r`n$t");$s.Write($r,0,$r.Length);$c.Close()}
```
From the Mac again: `curl --max-time 10 http://win.home.ray:8000`
- ✅ `<h1>Hello from Windows</h1>`. Close the window when done.

*(Optional, Mac as the server)* The same Linux commands work on the Mac if it has Python (`python3`). If the Mac offers to install "command line developer tools", you can skip this.

### 7d. "This machine only" page (localhost) — and the SSH-tunnel workaround
**Linux**:
```
python3 -m http.server 8001 --bind 127.0.0.1
```
From the Mac: `curl --max-time 10 http://linux.home.ray:8001`
- Expected ❌: a localhost-only program can't be reached over the network, even if you open its port.

Now reach it through mesh SSH instead (needs Step 6 done on Linux). On the **Mac**:
```
ssh -N -L 9001:localhost:8001 <linux-user>@linux.home.ray
```
Leave that window open; in a second Mac window:
```
curl http://localhost:9001
```
✅ You see the Linux folder listing. Press Ctrl+C in both the SSH window and the Linux window.

*About `--expose`:* plan §3.4 assumed Rayfish's `--expose` would share a localhost-only port. In v0.5.21 that option belongs only to `ray rootless`, a Linux mode that runs without admin rights and without the normal network card. It isn't part of the normal install on any system, so it is not tested here. Whether a rootless instance can run next to the normal service on the same Linux machine is **(not verified)**.

---

## Step 8 — Remove one machine and check it can no longer connect

Removal only works on a **plain member**, never on a coordinator. So do this **before** Step 9. Rayfish's source refuses it with: *"is a coordinator (holds the network key); kicking can't remove its access."*

1. **On the Mac** (the coordinator), remove Windows:
   ```
   ray kick home win
   ```
2. On the Mac and Linux:
   ```
   ray status
   ```
   ✅ `win` is no longer listed.
3. **On Windows**:
   ```
   ray status
   ray ping mac
   ping mac.home.ray
   ```
   ✅ The `home` network is gone from Windows' status and neither ping gets a reply. Rayfish says the removed machine deletes the network from its own saved settings.
4. From the **Mac**, try mesh SSH to Windows (`ssh <windows-user>@win.home.ray`).
   ✅ Fails: the name no longer resolves.
5. **Let Windows back in** for the next steps: on the Mac `ray invite home create --expires 1h`, then on Windows `ray join <new-code> --name home --hostname win`, then repeat Step 6a's `ray ssh allow …` lines on Linux and the Mac for `win`. (A removed machine can also *ask* to rejoin; that request waits for approval in `ray requests home` on the Mac. Don't approve anything you don't recognise.)

Write the result in the table.

---

## Step 9 — Make Linux the second coordinator

A **co-coordinator** holds the network's key: it can let new machines in, so the network doesn't depend on the Mac staying on (plan §4.1, B5). The plan's choice (option A) is **exactly two coordinators: the Mac and Linux**. Windows stays a plain member, so it can still be removed.

**On the Mac**:
```
ray admin home add linux
ray admin home list
```
✅ The list shows `mac` and `linux`, and not `win`. If Linux is offline it shows as `pending` until it connects.

**Check the price of this step**, on the Mac:
```
ray kick home linux
```
✅ Expected: **refused** ("… is a coordinator …"). Rayfish v0.5.21 has no command to take the key back (`ray admin` only has `add`, `cancel` and `list`). **A coordinator can never be removed**: if one is lost or stolen, the only fix is to destroy the network and make a new one. That's why the plan keeps it to two trusted machines. Windows, a plain member, could still be kicked as in Step 8 (don't do it again now). Note it in the results.

---

## Step 10 — Turn one machine off

1. Turn the **Mac** (the original coordinator) off, or in the Rayfish menu bar icon choose **Disconnect and Quit**.
2. On Linux and Windows, ping each other again (Step 4) and run `ray status`.
   ✅ They still reach each other. No machine is "the server".
3. **Admission without the Mac:** on Linux, make an invite and cancel it straight away:
   ```
   ray invite home create --expires 1h
   ray invite home list
   ray invite home revoke <id>
   ```
   (`<id>` is the invite's id from the list.) ✅ Linux can create invites while the Mac is off, so it really is a coordinator.
4. Turn the Mac back on / open Rayfish and click **Connect**. ✅ It reaches the others again within a minute or two.

---

## Step 11 — Phone hotspot (the most important test)

1. Turn on the hotspot on your phone.
2. Connect **one laptop** to the hotspot. The other machines stay on home Wi-Fi. Don't restart anything: Rayfish follows network changes by itself.
3. On that laptop:
   ```
   ray netcheck
   ```
   Note: home relay, and whether UDP works.
4. Wait a minute, then from the laptop `ray ping <home-machine>` and from a home machine `ray ping <laptop>`.
5. Write down: works or not, **and `D` or `R`** from the `selected=` part.

On a phone network, `relay` is likely. That is the case n0's relays exist for (plan B1, L9). A failure here is **useful information, not a disaster**.

**11b — automatic recovery:** switch the laptop back to home Wi-Fi without restarting anything. Wait 1–2 minutes. ✅ `ray ping` works again on its own, ideally back to `direct`.

**11c (optional) — terminal and web over the hotspot:** repeat one SSH connection (Step 6b) and one `curl` (Step 7b) while the laptop is on the hotspot.

---

## Step 12 — Same Wi-Fi, no internet

1. Unplug the internet cable from your router (keep the router and Wi-Fi on). Check a website doesn't load.
2. On two machines on that Wi-Fi: `ray ping <other>`.
3. If there is no reply, wait up to **10 minutes** and try again. Rayfish finds machines on the same Wi-Fi (mDNS) in windows that open every 5 minutes on the clock (:00, :05, :10…). How long it really takes with no internet at all is **(not verified)**.
4. Note the result and `D`/`R`. `R` can't happen here: with no internet there is no relay.
5. Plug the internet back in.

✅ = machines on the same Wi-Fi reach each other without internet (limit L1 solved for Rayfish).

---

## Step 13 — See and change relay and discovery settings

This shows which outside servers Rayfish uses, and what you can change (plan §4.1, §10).

**See** (any machine; on Windows in the administrator window):
```
ray config get relay
ray config get discovery-dns
ray config get mdns
ray netcheck
```
- Empty `relay` = the default: **n0's relays**. `netcheck` shows which one is your "home relay".
- Empty `discovery-dns` = the default lookup: **n0's lookup server** (`dns.iroh.link`) **plus the BitTorrent public DHT**.
- `mdns on` = finding machines on the same Wi-Fi.

What the values mean (from Rayfish's config code):
| Setting | Value | Effect |
|---|---|---|
| `relay` | `rayfish` | Adds the Rayfish author's relay (`relay.iroh.rayfish.xyz`); n0's stay as fallback |
| `relay` | `rayfish --replace` or `<url> --replace` | Uses **only** that relay. n0's are dropped. A relay that's down then cuts off relayed links |
| `relay` | `n0` or `ray config unset relay` | Back to n0's relays |
| `discovery-dns` | `rayfish` / `<url>` | Adds that lookup server |
| `discovery-dns` | `<value> --replace` | Uses **only** that server **and turns off the BitTorrent DHT** |
| `mdns` | `on` / `off` | Same-Wi-Fi discovery (`ray mdns on` / `ray mdns off`, takes effect at once) |

**There is no "relays off" setting** in v0.5.21. The code accepts only relay addresses or the presets above. Rayfish's own tests are the only place relays are switched off.

**Optional experiment — replace n0's relays with the Rayfish author's** (on every machine, then restart Rayfish):
```
ray config set relay rayfish --replace
```
Restart Rayfish so the change applies:
- Linux: `sudo ray restart`
- Windows (administrator): `ray restart`
- Mac app: in the Rayfish window click **Disconnect**, then **Connect** (or turn the **VPN connection** switch in the menu bar off and on). Whether a reconnect is enough for the app to pick up the change is **(not verified)**; if `ray netcheck` still shows an n0 relay, quit and reopen Rayfish.

Then `ray netcheck` should show `relay.iroh.rayfish.xyz` as home relay. Repeat the hotspot test (Step 11) if you want to see relayed traffic avoid n0. **Undo it afterwards** on every machine:
```
ray config unset relay
```
and restart again.

---

## Step 14 — Safety notes (plan §6)

- **Who has SSH access:** run `ray ssh show` on every machine. Only your own test machines should be listed, each with a named user.
- **Turn mesh SSH off** when not testing: `ray ssh off` (Mac app: Settings → Mesh SSH).
- **Invite codes are passwords.** Revoke unused ones: `ray invite home list`, then `ray invite home revoke <id>`.
- **Coordinators (Mac and Linux) hold the network key** and can't be removed (Step 9). Only give that role to machines you fully trust; keep it to two.
- **Open ports:** `ray firewall show` on each machine. Remove test rules when done (Step 15).
- **No work computers** (plan §8).
- **Relays:** while relayed, n0 sees which machines talk and when, not what they say.

---

## Step 15 — Clean up and uninstall (on each machine)

### 15a. Remove test settings
**Linux:**
```
ray ssh off
ray firewall show
ray firewall remove <index>
```
(`<index>` = the port-8000 rule's number.) If you used Ubuntu's firewall rule from Troubleshooting, remove it: `sudo ufw delete allow in on rayfish0 to any port 8000 proto tcp`. If mesh SSH added a UFW rule, `sudo ufw status numbered` shows a line with `rayfish0` and port `30022`; delete it with `sudo ufw delete <number>`.

**Windows** (administrator):
```
ray ssh off
ray firewall show
ray firewall remove <index>
Remove-NetFirewallRule -DisplayName "Rayfish test - web 8000"
```

**Mac:** Settings → turn off **Mesh SSH**; in **Firewall**, remove any rule you added.

**Every machine where you used `ssh`:** forget the test host keys, e.g. `ssh-keygen -R win.home.ray`, `ssh-keygen -R linux.home.ray`, `ssh-keygen -R mac.home.ray`.

### 15b. Leave and destroy the test network
Do it in this order: the plain member first, then the coordinators.

1. **Windows** (plain member, administrator PowerShell):
   ```
   ray leave home
   ```
   (`ray nuke` refuses here with `only the coordinator can nuke a network`.)
2. **Linux** (coordinator):
   ```
   ray nuke home --force
   ```
   ✅ It says `left network 'home'; other coordinators keep it running`: the Mac still holds the network.
3. **Mac** (the last coordinator):
   ```
   ray nuke home --force
   ```
   This destroys the network.

### 15c. Uninstall

**Linux:**
```
sudo ray stop
sudo ray uninstall
sudo rm -f /usr/local/bin/ray
sudo rm -rf /etc/rayfish /var/lib/rayfish /var/log/rayfish
sudo groupdel rayfish
rm -rf ~/rayfish-test
ls /etc/NetworkManager/conf.d/rayfish-dns.conf
```
✅ The last line says `No such file or directory`. If the file exists, delete it with `sudo rm` and restart your computer.
(`groupdel` may say the group doesn't exist; that's fine.)

**Windows:**
1. Rayfish tray icon → **Disconnect and Quit**.
2. Settings → Apps → Installed apps → **Rayfish** → ⋯ → **Uninstall**.
3. In an administrator PowerShell, remove what the uninstaller leaves behind: Rayfish's own firewall rules (ping and SSH) and its settings folder, **which holds this machine's Rayfish identity key**:
   ```
   Get-NetFirewallRule -Group Rayfish | Remove-NetFirewallRule
   Remove-Item -Recurse -Force C:\ProgramData\rayfish
   ```
   An error saying nothing was found is fine.

**Mac:**
1. Menu bar Rayfish icon → **Disconnect and Quit**.
2. Drag **Rayfish** from Applications to the Trash and empty it. macOS should then remove its network extension, VPN entry and login helper. Check System Settings → VPN and → General → Login Items & Extensions, and remove anything named Rayfish that's left **(not verified)**.
3. Remove the shell command: open `~/.zshrc` in TextEdit (`open -e ~/.zshrc`) and delete the lines from `# Rayfish command` to `# End Rayfish command`. Save.

**Finally:** delete any invite codes you saved (USB stick, notes).

---

## Results — fill in

Mark ✅ / ❌, and for connection tests `D` (direct) or `R` (relay).

| Test | Mac ↔ Linux | Mac ↔ Windows | Linux ↔ Windows |
|---|---|---|---|
| 1. Installed (✅ per system: Mac / Win / Linux) | | | |
| 3. Join with one-time code; reused code refused | | | |
| 4. `ray ping` by name (D/R) | | | |
| 4. System ping by `.home.ray` name | | | |
| 6. Mesh SSH, no password (Windows = PowerShell) | | | |
| 6c. Not-allowed user refused | | | |
| 7b. Web page by port (IPv6 listener) | | | |
| 7c. IPv4-only page: Linux ✅ via bridge, Windows ❌ then ✅ on IPv6 | | | |
| 7d. Localhost page: ❌ direct, ✅ via SSH tunnel | | | |
| 8. Removed machine can't connect | | | |
| 9. Mac + Linux coordinators; kicking Linux refused | | | |
| 10. Mac off → others still connected; Linux can invite | | | |
| 11. Laptop on phone hotspot (D/R) | | | |
| 11b. Back to home Wi-Fi, recovers by itself | | | |
| 12. Same Wi-Fi, no internet | | | |
| 13. Relay replaced with `rayfish` (optional) | | | |

Error text when reusing an invite code: ______________________
`ray netcheck` on the hotspot: home relay ________ UDP ________

---

## What the results mean (plan §4.4)

The decision rule in plan §4.4 says: **A (Rayfish)** if Rayfish passes on all three systems **and** I accept n0's relays as an encrypted fallback (or will replace them later). Otherwise **B (EdgeVPN)** if it passes, including Windows. Both fail → fix one, or **C**.

| Result | Meaning | Next (§4.4) |
|---|---|---|
| Steps 3–8 and 10 ✅ on all three systems | Rayfish works as a base | Rule 1 → **A**, if the relay question (§10) is answered "yes" |
| Hotspot works only with `R` | Works thanks to n0's relays | Decide §10: accept n0, replace with own/Rayfish relay (Step 13), or treat as fail |
| Hotspot fails even with relays | Rayfish doesn't cover B1 on this network | Compare with EdgeVPN's hotspot result; may still be **A** if home networks are what matters |
| Windows fails install, join or SSH | Fails "all three systems" | Rule 2 → **B** if EdgeVPN passes on Windows; bring me the error text |
| 7c Windows IPv4 ❌ | Expected (no bridge on Windows), **not** a fail | Nestwork must make Windows services listen on IPv6 or tunnel them (§3.4) |
| 7d localhost ❌ directly | Expected in the normal install, **not** a fail | Nestwork shares localhost ports through SSH tunnels, not `--expose` (fix plan §3.4) |
| 9: coordinator can't be kicked | Real design limit, expected | Already decided (option A): two trusted coordinators, all others removable members. A lost coordinator → make a new network |
| 12 ✅ | L1 solved | — |
| Nothing connects | Setup problem | Troubleshooting below |

---

## Troubleshooting

| You see | Fix |
|---|---|
| `ray: command not found` (Mac) | Open a **new** Terminal window after Settings → **Install shell command**. |
| `ray: command not found` (Windows) | Open a **new** PowerShell window after installing. |
| `ray: command not found` (Linux) | Run `export PATH="/usr/local/bin:$PATH"` and try again. |
| `rayfish daemon is not running` | Linux: `sudo ray up`. Windows: open Rayfish from the Start menu, then `ray up` in administrator PowerShell. Mac: open Rayfish and click **Connect**. |
| A permission error on Windows | Use **Run as administrator** for PowerShell. |
| A permission error on Linux | Run `sudo ray up` once more; it grants your user access. |
| `ray ping` works but `ping …home.ray` says unknown host | Magic DNS isn't set up on that machine. Check `ray config get dns` says `partial` or `on`. On a Mac use `ping6`, not `ping`. |
| SSH asks for a password | The machine you connect **to** hasn't allowed you: run `ray ssh show` there, and check `ray ssh on` and the `-u` user name. The password prompt comes from the system's own SSH server, not Rayfish. |
| SSH to Linux hangs | Linux firewall. Rayfish normally adds its own rule for UFW. With firewalld/nftables it prints the command to run; check `ray logs --since 10m`. |
| Web page: ping works, `curl` hangs | 1) Port not opened in Rayfish: `ray firewall add in allow -p tcp -P 8000 --network home` on the **server**. Check with `ray firewall test <client> tcp:8000`. 2) Linux firewall (Ubuntu): `sudo ufw allow in on rayfish0 to any port 8000 proto tcp`. 3) Windows firewall: the `New-NetFirewallRule` line from Step 7c. |
| A browser can't open `http://linux.home.ray:8000` but `curl` can | Browser DNS behaviour with IPv6-only names **(not verified)**; record it, try another browser. |
| A machine stays `offline` in `ray status` | Run `ray ping <name>` (this reconnects), wait a minute. Check `ray netcheck` on both sides. |
| `ray join` waits or says pending | The code was used, expired, or no coordinator is online. Make a fresh code on the Mac. |

**Stuck?** Run `ray logs --since 10m` on the machine with the problem, copy the last ~20 lines (remove any invite code that appears) and bring them back to me.

---

## Sources

All checked at Rayfish tag **v0.5.21** (commit `26b7703`, 2026-12-06):
- README: install per system, Windows mesh SSH (`ray ssh allow <network> <peer> -u <windows-user>`), rootless mode — https://github.com/rayfish/rayfish/blob/v0.5.21/README.md
- Official docs (full text: https://rayfish.xyz/llms-full.txt): [Getting Started](https://rayfish.xyz/docs/02-getting-started) (install, create, invite, join, who can run `ray`, Windows), [Magic DNS](https://rayfish.xyz/docs/04-magic-dns), [Local Device Firewall](https://rayfish.xyz/docs/08-local-device-firewall), [Mesh SSH](https://rayfish.xyz/docs/09-mesh-ssh), [Configuration](https://rayfish.xyz/docs/12-configuration) (`relay`, `discovery-dns`, IPv4-only services), [Membership](https://rayfish.xyz/docs/14-membership), [Network Lifecycle](https://rayfish.xyz/docs/15-network-lifecycle) (kick refused for coordinators), [Transport](https://rayfish.xyz/docs/21-transport) (relays), [Peer Discovery](https://rayfish.xyz/docs/24-peer-discovery)
- CLI definition (every command and flag above): `src/cli/args.rs`; ping output (`selected=direct|relay`): `src/cli/connect.rs`; status `via` column: `src/cli/status.rs`
- Settings keys: `ray-proto/src/settings.rs`; relay/discovery presets and `--replace`: `src/config/schema.rs`, `src/config/settings.rs`; relays never disabled outside tests: `src/transport.rs`
- Firewall default (inbound TCP/UDP denied, ping allowed): `src/firewall.rs`; IPv4 bridge (Linux/macOS, TCP < 32768, not `127.0.0.1`): `src/v4bridge.rs`, CHANGELOG
- Kick refused for coordinators: `src/daemon/mesh/runtime.rs`; `ray admin` actions: `src/cli/args.rs` (`AdminAction`)
- Windows: ICMPv6 rule `src/tun/windows_firewall.rs`, SSH rule `src/ssh_windows/host_firewall.rs` (both in firewall group `Rayfish`), S4U logon and PowerShell `src/ssh_windows/login.rs`, MSI `wix/main.wxs`, settings folder `C:\ProgramData\rayfish` `src/config/paths.rs`
- Linux: install script `install.sh` (`RAY_VERSION`), uninstall `src/cli/update.rs`, folders `src/config/paths.rs`, `src/logdir.rs`, `rayfish` group `src/cli/service.rs`, UFW rule for SSH `src/hostfw.rs`, NetworkManager drop-in `src/dns/config/linux_backend.rs`
- Mac: app and helper `macos/README.md`, **Install shell command** `macos/Rayfish/App/ShellCommandInstaller.swift`
- Release files: https://github.com/rayfish/rayfish/releases/tag/v0.5.21
