# EdgeVPN test, step by step

> Past record (2026-12-06), written before any Nestwork code. Rayfish (v0.5.21) became Nestwork's network base; EdgeVPN was the backup and Nestwork does not use it.

Step 0b of [the plan](plan.md) (§9): can EdgeVPN (Option B, the backup; Rayfish, Option A, was tested first) connect a Mac, Windows and Linux machine, at home and on a phone hotspot? Written for EdgeVPN v0.37.4, checked against its docs and code. About an hour; needs 2-3 machines with admin rights and a phone hotspot.

## Before you start

- Nothing stays installed: EdgeVPN runs only while its window is open, and its network card goes with it.
- The token (Step 2) is a password: anyone with it can join. Never post, email or chat it; delete it in Step 10.
- EdgeVPN's dashboard has no password. Keep it on `localhost`, as below. Never change that.
- No work computers (plan §8). On Windows, use an administrator PowerShell for everything.

## Your machines

Test addresses: Mac `10.1.0.11`, Linux `10.1.0.12`, Windows `10.1.0.13`. With two machines, skip the missing one.

## Step 1: download EdgeVPN (on each machine)

Mac:
```
mkdir -p ~/edgevpn-test && cd ~/edgevpn-test
curl -fLO "https://github.com/mudler/edgevpn/releases/download/v0.37.4/edgevpn-v0.37.4-Darwin-$(uname -m).tar.gz"
tar -xzf edgevpn-v0.37.4-Darwin-*.tar.gz
ls -l edgevpn
```

Linux:
```
mkdir -p ~/edgevpn-test && cd ~/edgevpn-test
ARCH=$(uname -m); [ "$ARCH" = aarch64 ] && ARCH=arm64
curl -fLO "https://github.com/mudler/edgevpn/releases/download/v0.37.4/edgevpn-v0.37.4-Linux-$ARCH.tar.gz"
tar -xzf edgevpn-v0.37.4-Linux-*.tar.gz
ls -l edgevpn
```

Windows, plus `wintun.dll`, the network-card driver from the makers of WireGuard (on ARM, replace `x86_64` and `amd64` with `arm64`):
```
New-Item -ItemType Directory -Force C:\edgevpn-test | Out-Null; cd C:\edgevpn-test
curl.exe -fLO "https://github.com/mudler/edgevpn/releases/download/v0.37.4/edgevpn-v0.37.4-Windows-x86_64.tar.gz"
tar -xzf edgevpn-v0.37.4-Windows-x86_64.tar.gz
curl.exe -fLo wintun.zip "https://www.wintun.net/builds/wintun-0.14.1.zip"
Expand-Archive wintun.zip -DestinationPath . -Force
Copy-Item .\wintun\bin\amd64\wintun.dll .
dir edgevpn.exe, wintun.dll
```

## Step 2: create the token (on the Mac only)

```
cd ~/edgevpn-test
./edgevpn -g -b > token.txt
cat token.txt
```
Copy `token.txt` (one line, no extra spaces) to `~/edgevpn-test/token.txt` on Linux and `C:\edgevpn-test\token.txt` on Windows, by USB stick, AirDrop or a password manager; never email or chat.

## Step 3: start EdgeVPN (on each machine)

Keep the window open. Mac (only `utun` card names work; without `--interface utun42`: `Interface name must be utun[0-9]+`):
```
cd ~/edgevpn-test
sudo ./edgevpn --token "$(cat token.txt)" --address 10.1.0.11/24 --interface utun42 --api
```

Linux:
```
cd ~/edgevpn-test
sudo ./edgevpn --token "$(cat token.txt)" --address 10.1.0.12/24 --api
```

Windows (Allow `edgevpn.exe` on networks if asked):
```
cd C:\edgevpn-test
$token = (Get-Content .\token.txt -Raw).Trim()
.\edgevpn.exe --token $token --address 10.1.0.13/24 --api
```

Then wait 5-10 minutes. EdgeVPN's docs: *"Wait at least 5 mins, it depends on the network behind the hosts."*

## Step 4: do they see each other? (on each machine)

http://localhost:8080 → Machines should list the others' `10.1.0.x` addresses. Note how many minutes it took; still empty after 10 minutes, see Troubleshooting.

## Step 5: ping test

Windows blocks ping by default. Allow it from the test network only (Step 10 removes it):
```
New-NetFirewallRule -DisplayName "EdgeVPN test - allow ping" -Direction Inbound -Protocol ICMPv4 -IcmpType 8 -RemoteAddress 10.1.0.0/24 -Action Allow
```
From a second terminal, ping every pair. Mac or Linux:
```
ping -c 4 10.1.0.12
```
Windows:
```
ping 10.1.0.11
```
Pass: `64 bytes from 10.1.0.12 … time=… ms` or `Reply from 10.1.0.11`. Fail: `Request timeout`, `Destination host unreachable` or `100% packet loss`.

## Step 6: open a web page across machines (the "port" test)

On Linux (`--bind 10.1.0.12` keeps the page off your Wi-Fi; no Linux: use the Mac and `10.1.0.11`):
```
mkdir -p ~/edgevpn-test/web && cd ~/edgevpn-test/web
echo '<h1>Hello from Linux over EdgeVPN</h1>' > index.html
python3 -m http.server 8000 --bind 10.1.0.12
```
http://10.1.0.12:8000 on the Mac and Windows should show "Hello from Linux over EdgeVPN". Ctrl+C stops it.

## Step 7: turn one machine off

Ctrl+C in one EdgeVPN window. The others should still ping each other: no machine is "the server". Restart with ↑ and Enter.

## Step 8: phone hotspot (the most important test)

Move one laptop to the phone's hotspot and restart its EdgeVPN (Ctrl+C, ↑, Enter). Within 10 minutes, ping both ways. A failure is the known limit B1 (some phone networks block direct connections).

8b (optional): back on home Wi-Fi without restarting, does ping recover within 5-10 minutes?

Also worth trying: other networks you really use, such as a café. Not a work device.

## Step 9 (optional): same Wi-Fi, no internet

Unplug the router's internet cable (Wi-Fi stays on), restart EdgeVPN on two machines, wait 5 minutes and ping. A pass solves limit L1 for EdgeVPN. Plug the internet back in.

## Step 10: clean up (on each machine)

1. Ctrl+C in every EdgeVPN window.
2. Windows: remove the ping rule and the Step 3 "Allow" ("nothing found" is fine):
   ```
   Remove-NetFirewallRule -DisplayName "EdgeVPN test - allow ping"
   Get-NetFirewallApplicationFilter -Program "C:\edgevpn-test\edgevpn.exe" | Get-NetFirewallRule | Remove-NetFirewallRule
   ```
3. Delete the test folder and the token in it:
   - Mac / Linux:
     ```
     cd ~ && rm -rf ~/edgevpn-test
     ```
   - Windows:
     ```
     cd C:\ ; Remove-Item -Recurse -Force C:\edgevpn-test
     ```
4. Delete every other copy of the token.

## What the results mean

- All pass, Windows included: EdgeVPN works as a base; compare with Rayfish and decide (plan §4.4).
- Windows web page works but ping fails: most likely Windows blocking ping. Counts as a pass.
- Windows fails everything: matches EdgeVPN's open bug [#973](https://github.com/mudler/edgevpn/issues/973). Fix or report it, or rely on Rayfish (Option A) or an own agent (Option C).
- Home works, hotspot fails: the expected limit B1, since EdgeVPN has no relays. Rayfish may cover it with relays (plan §4.1, §10).
- Nothing after 10 minutes: a setup problem.

## Troubleshooting

| You see | Fix |
|---|---|
| `Interface name must be utun[0-9]+` (Mac) | Add `--interface utun42` (Step 3). |
| `operation not permitted` (Mac/Linux) | Start the command with `sudo`. |
| `permission denied: ./edgevpn` | `chmod +x edgevpn`. |
| An error mentioning `wintun` | `wintun.dll` is not in `C:\edgevpn-test`, or PowerShell is not administrator. |
| Windows Security removes `edgevpn.exe` | Antivirus flags some VPN tools. Restore it only if it came from the Step 1 commands (official release). |
| `address already in use` mentioning 8080 | Add `--api-listen 127.0.0.1:8081` and open http://localhost:8081. |
| Machines never appear | 1) Same `token.txt` everywhere. 2) Correct clocks (EdgeVPN uses time to find peers). 3) Restart all and wait 10 minutes. 4) Linux: `sudo sysctl -w net.core.rmem_max=2500000` (EdgeVPN's troubleshooting page), then restart. |
| Web page fails, ping works (Linux) | Ubuntu: `sudo ufw allow from 10.1.0.0/24 to any port 8000 proto tcp`. Fedora: `sudo firewall-cmd --add-port=8000/tcp` (resets on reboot). |
| Ping to the Mac fails, Mac pings out fine | macOS Firewall stealth mode: System Settings → Network → Firewall → Options. |
| Home network already uses `10.1.0.` | Use `10.77.0.11` / `.12` / `.13` (and `10.77.0.0/24` in the Windows rule). |

Still stuck: the last ~20 lines of the EdgeVPN window, with any token removed.

## Sources

- EdgeVPN: https://github.com/mudler/edgevpn, release v0.37.4 (2026-12-04); docs: [your first network](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/tutorials/your-first-network.md), [run as a VPN](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/how-to/run-as-a-vpn.md), [CLI flags](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/reference/cli/_index.md), [API has no authentication](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/reference/api.md), [troubleshooting](https://github.com/mudler/edgevpn/blob/HEAD/docs/content/en/docs/troubleshooting.md)
- Mac `utun` naming rule: `syscalls_darwin.go` in https://github.com/mudler/water (the network-card library EdgeVPN uses)
- Windows driver: Wintun 0.14.1, https://www.wintun.net
