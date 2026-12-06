# EdgeVPN Test — Step by Step

> **Goal:** before building anything, find out whether EdgeVPN can connect my Mac, Windows and Linux machines — at home and on a phone hotspot.
> This is step 0b of [my plan](plan.md) (§9). EdgeVPN is now the **backup** (Option B); Rayfish (Option A) is tested first.
> **Time:** about 1 hour. **Needs:** 2–3 machines, the admin password on each, a phone with a hotspot.
> Written 2026-12-06 for EdgeVPN **v0.37.4**. Commands checked against EdgeVPN's own docs and code.

---

## Before you start — read this

- **Nothing is installed permanently.** EdgeVPN runs only while its window is open. Close the window → it stops and its network card disappears.
- **The token is a password.** In Step 2 you create a long code called a *token*. Anyone who has it can join your test network. Don't post it, don't email or chat it. Delete it at the end (Step 10).
- **EdgeVPN's dashboard has no password.** These steps keep it on this machine only (`localhost`). Never change that.
- **Don't use a work computer** (plan §8).

**How to open a terminal:**
- **Mac:** press ⌘ Space, type **Terminal**, press Enter.
- **Linux:** usually Ctrl+Alt+T.
- **Windows:** Start menu → type **PowerShell** → right-click **Windows PowerShell** → **Run as administrator** → Yes. *Every Windows command in this guide needs this administrator window.*

**How to run a command:** copy everything in a grey box, paste it into the terminal, press Enter. Wait until it finishes before the next box.

**When asked for a password** (Mac/Linux, after `sudo`): type your login password. Nothing shows while you type — that's normal.

---

## Your machines

Each machine gets a test address. Use exactly these in the steps below. Only two machines? Skip the missing one.

| Machine (your name for it) | System | Test address |
|---|---|---|
| ________________ | Mac | `10.1.0.11` |
| ________________ | Linux | `10.1.0.12` |
| ________________ | Windows | `10.1.0.13` |

---

## Step 1 — Download EdgeVPN (on each machine)

### Mac
```
mkdir -p ~/edgevpn-test && cd ~/edgevpn-test
curl -fLO "https://github.com/mudler/edgevpn/releases/download/v0.37.4/edgevpn-v0.37.4-Darwin-$(uname -m).tar.gz"
tar -xzf edgevpn-v0.37.4-Darwin-*.tar.gz
ls -l edgevpn
```
✅ The last line shows a file called `edgevpn`.

### Linux
```
mkdir -p ~/edgevpn-test && cd ~/edgevpn-test
ARCH=$(uname -m); [ "$ARCH" = aarch64 ] && ARCH=arm64
curl -fLO "https://github.com/mudler/edgevpn/releases/download/v0.37.4/edgevpn-v0.37.4-Linux-$ARCH.tar.gz"
tar -xzf edgevpn-v0.37.4-Linux-*.tar.gz
ls -l edgevpn
```
✅ The last line shows a file called `edgevpn`.
If you see `curl: command not found`: run `sudo apt install curl` (Ubuntu/Debian) or `sudo dnf install curl` (Fedora), then try again.

### Windows (administrator PowerShell)
Windows also needs one small extra file, **wintun.dll** — the official network-card driver from the makers of WireGuard.
```
New-Item -ItemType Directory -Force C:\edgevpn-test | Out-Null; cd C:\edgevpn-test
curl.exe -fLO "https://github.com/mudler/edgevpn/releases/download/v0.37.4/edgevpn-v0.37.4-Windows-x86_64.tar.gz"
tar -xzf edgevpn-v0.37.4-Windows-x86_64.tar.gz
curl.exe -fLo wintun.zip "https://www.wintun.net/builds/wintun-0.14.1.zip"
Expand-Archive wintun.zip -DestinationPath . -Force
Copy-Item .\wintun\bin\amd64\wintun.dll .
dir edgevpn.exe, wintun.dll
```
✅ The last command lists both `edgevpn.exe` and `wintun.dll`.
*Windows on an ARM processor (e.g. Snapdragon laptops)?* Replace `x86_64` with `arm64` and `amd64` with `arm64`.

---

## Step 2 — Create the test network password (token) — on the Mac only

```
cd ~/edgevpn-test
./edgevpn -g -b > token.txt
cat token.txt
```
✅ One long line of letters and numbers appears. That is your token, saved in `token.txt`.
(No Mac? Do this on Linux — same commands.)

**Copy `token.txt` to the other machines**, into their test folder:
- Linux → `~/edgevpn-test/token.txt`
- Windows → `C:\edgevpn-test\token.txt`

Good ways: USB stick, AirDrop, or a password manager's secure note. Not email or chat.
If you paste it into Notepad on Windows: one single line, no extra spaces, save as `token.txt`.

---

## Step 3 — Start EdgeVPN (on each machine)

**Leave this window open** — closing it stops EdgeVPN. Lots of text will scroll by; that's normal.

### Mac
```
cd ~/edgevpn-test
sudo ./edgevpn --token "$(cat token.txt)" --address 10.1.0.11/24 --interface utun42 --api
```
*Why `--interface utun42`:* a Mac only accepts network-card names starting with "utun". Without it you get the error `Interface name must be utun[0-9]+`.

### Linux
```
cd ~/edgevpn-test
sudo ./edgevpn --token "$(cat token.txt)" --address 10.1.0.12/24 --api
```

### Windows (administrator PowerShell)
```
cd C:\edgevpn-test
$token = (Get-Content .\token.txt -Raw).Trim()
.\edgevpn.exe --token $token --address 10.1.0.13/24 --api
```
If Windows asks whether to allow `edgevpn.exe` on networks: click **Allow**.

**Now wait 5–10 minutes.** EdgeVPN's own docs say: *"Wait at least 5 mins, it depends on the network behind the hosts."*

---

## Step 4 — Do they see each other? (on each machine)

Open a web browser **on the same machine** and go to: **http://localhost:8080**

This is EdgeVPN's dashboard. Open the **Machines** page.
- ✅ The other machines are listed with their `10.1.0.x` addresses → go on.
- ❌ Still empty after 10 minutes → see **Troubleshooting** at the end.

Write the number of minutes it took in the results table.

---

## Step 5 — Ping test (can they reach each other?)

**First, on Windows only:** Windows blocks ping by default. Open a **second** administrator PowerShell window and run:
```
New-NetFirewallRule -DisplayName "EdgeVPN test - allow ping" -Direction Inbound -Protocol ICMPv4 -IcmpType 8 -RemoteAddress 10.1.0.0/24 -Action Allow
```
This only lets machines on the test network ping. Step 10 removes it.

**Now on each machine**, open a **second** terminal window (the first one keeps EdgeVPN running) and ping the others. Change the address to the machine you want to reach.

Mac / Linux (example: reach Linux):
```
ping -c 4 10.1.0.12
```
Windows (example: reach the Mac):
```
ping 10.1.0.11
```
- ✅ Mac/Linux show `64 bytes from 10.1.0.12 … time=… ms`. Windows shows `Reply from 10.1.0.11`.
- ❌ `Request timeout`, `Destination host unreachable` or `100% packet loss`.

Try every pair. Note each result in the table.

---

## Step 6 — Open a web page across machines (the "port" test)

This checks the thing you want later: reaching a web app or database on another machine **by port**. You'll run a tiny web page on Linux (Linux has Python built in) and open it from the other machines.

**On Linux**, in a new terminal window:
```
mkdir -p ~/edgevpn-test/web && cd ~/edgevpn-test/web
echo '<h1>Hello from Linux over EdgeVPN</h1>' > index.html
python3 -m http.server 8000 --bind 10.1.0.12
```
`--bind 10.1.0.12` means the page is reachable **only** through the test network — not from your Wi-Fi.

**On the Mac and on Windows**, open a browser and go to: **http://10.1.0.12:8000**
- ✅ You see "Hello from Linux over EdgeVPN".
- When done, go back to the Linux window and press **Ctrl+C** to stop the page.

*No Linux machine?* Run the same three commands on the Mac, with `10.1.0.11` instead of `10.1.0.12`. If the Mac offers to install "command line developer tools", click **Install** (takes a few minutes) — or skip this step.

---

## Step 7 — Turn one machine off

1. On one machine, click into its EdgeVPN window and press **Ctrl+C**. EdgeVPN stops.
2. On the remaining machines, ping each other again (Step 5).
   - ✅ They still reach each other — no machine is "the server".
3. Start the stopped one again: in its EdgeVPN window press the **↑ arrow key** (brings back the last command), then Enter.

---

## Step 8 — Phone hotspot (the most important test)

1. Turn on the hotspot on your phone.
2. Connect **one laptop** to the hotspot. The other machines stay on home Wi-Fi.
3. On that laptop: in the EdgeVPN window press **Ctrl+C**, then ↑ and Enter to restart it on the new network.
4. Wait up to 10 minutes. Ping from the laptop to a home machine, and back.
5. Write down the result.

A failure here is **useful information, not a disaster** — it is the known limit B1 in the plan (some phone networks block direct connections).

**8b (optional) — automatic recovery:** switch the laptop back to home Wi-Fi **without** restarting EdgeVPN. Wait 5–10 minutes. Does ping work again on its own?

**Also worth trying** (optional): any other network you really use — a café, a friend's place. Not a work device.

---

## Step 9 (optional) — Same Wi-Fi, no internet

1. Unplug the internet cable from your router (keep the router and Wi-Fi on).
2. On two machines on that Wi-Fi: Ctrl+C, then ↑ and Enter to restart EdgeVPN.
3. Wait 5 minutes, then ping.
4. Plug the internet back in.

✅ = machines on the same Wi-Fi find each other without internet (limit L1 solved for EdgeVPN).

---

## Step 10 — Clean up (on each machine)

1. In every EdgeVPN window press **Ctrl+C**. The test network card disappears.
2. **Windows only** — remove the firewall rules from this test:
   ```
   Remove-NetFirewallRule -DisplayName "EdgeVPN test - allow ping"
   Get-NetFirewallApplicationFilter -Program "C:\edgevpn-test\edgevpn.exe" | Get-NetFirewallRule | Remove-NetFirewallRule
   ```
   (The second line removes the "Allow" you may have clicked in Step 3. An error saying nothing was found is fine.)
3. Delete the test folder — **this deletes the folder and the token in it**:
   - Mac / Linux:
     ```
     cd ~ && rm -rf ~/edgevpn-test
     ```
   - Windows:
     ```
     cd C:\ ; Remove-Item -Recurse -Force C:\edgevpn-test
     ```
4. Delete the token from wherever you copied it (USB stick, password manager note).

---

## Results — fill in

| Test | Mac ↔ Linux | Mac ↔ Windows | Linux ↔ Windows |
|---|---|---|---|
| 4. See each other in the dashboard | | | |
| 5. Ping, home Wi-Fi | | | |
| 6. Web page by port | | | |
| 7. One machine off → others still connected | | | |
| 8. Laptop on phone hotspot | | | |
| 8b. Back to home Wi-Fi, recovers by itself | | | |
| 9. Same Wi-Fi, no internet (optional) | | | |

Minutes until machines first saw each other: ______

---

## What the results mean

| Result | Meaning | Next |
|---|---|---|
| Everything ✅, including Windows | EdgeVPN works as a base | Compare with the Rayfish results, then decide (plan §4.4) |
| Windows: web page works, ping fails | Most likely just Windows blocking ping, not EdgeVPN | Counts as a pass |
| Windows fails everything | Matches EdgeVPN's open bug [#973](https://github.com/mudler/edgevpn/issues/973) | Bring me the error text → fix/report it, or rely on Rayfish (Option A) / own agent (Option C) |
| Home works, hotspot fails | The expected limit B1 — EdgeVPN has no relays | Rayfish may cover this with relays (plan §4.1, §10) |
| Nothing connects after 10 minutes | Setup problem | Troubleshooting below |

---

## Troubleshooting

| You see | Fix |
|---|---|
| `Interface name must be utun[0-9]+` (Mac) | You left out `--interface utun42`. Use the exact Mac command from Step 3. |
| `operation not permitted` (Mac/Linux) | The command must start with `sudo`. |
| `permission denied: ./edgevpn` | Run `chmod +x edgevpn`, then try again. |
| An error mentioning `wintun` (Windows) | `wintun.dll` is not in `C:\edgevpn-test`, or PowerShell was not opened with **Run as administrator**. |
| Windows Security removes `edgevpn.exe` | Antivirus sometimes flags VPN tools. Restore it only if you downloaded it with the Step 1 commands (official GitHub release). |
| `address already in use` mentioning 8080 | Another program uses 8080. Add `--api-listen 127.0.0.1:8081` to the Step 3 command and open http://localhost:8081. |
| Machines never appear | 1) Every machine must use the **same** `token.txt` — don't create a new one per machine. 2) Every machine's clock must be correct (set time automatically) — EdgeVPN uses the time to find peers. 3) Restart EdgeVPN on all machines and wait 10 minutes. 4) Linux: run `sudo sysctl -w net.core.rmem_max=2500000` (from EdgeVPN's troubleshooting page), then restart. |
| Web page fails, ping works (Linux) | Linux firewall. Ubuntu: `sudo ufw allow from 10.1.0.0/24 to any port 8000 proto tcp`. Fedora: `sudo firewall-cmd --add-port=8000/tcp` (resets on reboot). |
| Ping to the Mac fails, Mac pings out fine | macOS Firewall "stealth mode" ignores ping: System Settings → Network → Firewall → Options. |
| Your home network already uses addresses starting `10.1.0.` | Use `10.77.0.11` / `.12` / `.13` everywhere instead (and `10.77.0.0/24` in the Windows rule). |

**Stuck?** Copy the last ~20 lines of text from the EdgeVPN window (remove the token if it appears) and bring them back to me.

---

## Sources
- EdgeVPN: https://github.com/mudler/edgevpn — release v0.37.4 (2026-12-04); docs: [your first network](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/tutorials/your-first-network.md), [run as a VPN](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/how-to/run-as-a-vpn.md), [CLI flags](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/reference/cli/_index.md), [API has no authentication](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/reference/api.md), [troubleshooting](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/troubleshooting.md)
- Mac `utun` naming rule: `syscalls_darwin.go` in https://github.com/mudler/water (the network-card library EdgeVPN uses)
- Windows driver: Wintun 0.14.1 — https://www.wintun.net
