# Windows peer setup without an Administrator shell (for the agent on the Windows machine)

> Past record (2026-12-07). It says Nestwork does not run on Windows; today `install.ps1` installs it for your account with no administrator rights, and only `-WithRayfish` asks for one Windows administrator prompt ([install.md §9](install.md#9-windows-installps1)).

Goal: make this machine a Rayfish v0.5.21 peer on network `home`, reachable from the Mac over Rayfish mesh SSH and SFTP, so the Mac can test `nestwork` against it. This shell is not elevated and the user cannot restart it as Administrator. Rayfish for Windows installs a LocalSystem service, which needs admin once, so try the paths below that need no elevated shell and use the first that works.

Values from the user:

| Value | This machine |
|---|---|
| `HOSTNAME` | `win1` (the second Windows machine: `win2`) |
| Network | `home` |
| Mac's name on the network | `mac` |
| Mac's mesh IPv6 | `<MAC_MESH_IPV6>` |
| Invite code | ask the user at the join step; single use, never write it to a file or the report |

## Rules (hard limits)

- Use only documented, user-level means. Never bypass UAC, change UAC or registry policy, use exploits, scheduled-task or service tricks, or anything that gains admin rights the user did not give.
- Do not stop, start or reconfigure the Windows `sshd` service.
- Do not run a command that would show a UAC prompt: it waits for a click on a desktop nobody can see.
- If a step fails, read the error, try the documented fix once, then report. Keep every output.
- Rayfish is pinned: always `v0.5.21`, never "latest".

## 1. Collect facts (read only)

```powershell
whoami
whoami /groups | Select-String -Pattern 'S-1-5-32-544|Mandatory Label'
net localgroup Administrators
Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' |
  Select-Object EnableLUA, ConsentPromptBehaviorAdmin, PromptOnSecureDesktop
Get-Command ray -ErrorAction SilentlyContinue; Get-Service *rayfish* -ErrorAction SilentlyContinue
wsl --status
wsl -l -v
```

Then:
- Rayfish installed and its service running: go to Path A, step A3 (joining may still work).
- User in Administrators and `ConsentPromptBehaviorAdmin` is `0` (elevate without prompting), or `EnableLUA` is `0`: Path A.
- Otherwise, if `wsl --status` answers: Path B.
- Neither: Path C (report and stop).

## Path A: native Rayfish for Windows via a prompt-free elevation

Only when step 1 says so, so no UAC prompt can appear.

A1. Write the steps to a script and run it elevated, with a log:

```powershell
$log = "$env:TEMP\rayfish-setup.log"
$script = "$env:TEMP\rayfish-setup.ps1"
@'
$ErrorActionPreference = 'Continue'
$env:RAY_VERSION = 'v0.5.21'
irm https://rayfish.xyz/install.ps1 | iex
if (-not (Test-Path "$env:windir\System32\OpenSSH\sftp-server.exe")) {
  Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0
}
'@ | Set-Content $script
Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command',"& '$script' *> '$log'"
Get-Content $log
```

A2. Check, in a new shell for PATH or with `& "$env:ProgramFiles\Rayfish\ray.exe"`:
`ray --version` gives `0.5.21`, `Get-Service *rayfish*` is Running, and
`Test-Path "$env:windir\System32\OpenSSH\sftp-server.exe"` is True.

A3. Join and turn on SSH. Try unelevated first. If Rayfish says it needs admin or operator rights, run the same commands through the A1 pattern:

```powershell
ray join --hostname <HOSTNAME> <invite-code>
ray status
ray ssh on
ray ssh allow home mac -u <windows-user>
ray ssh show
ping -6 -n 3 <MAC_MESH_IPV6>
Set-Content -Path "$HOME\nestwork-test.txt" -Value "hello from <HOSTNAME>"
```

`<windows-user>` is the user part of `whoami` (local accounts only). Never use `-u '*'`.

## Path B: Rayfish for Linux inside WSL2 (needs no Windows admin)

WSL distros run as the Windows user, and `wsl -u root` is root inside the distro only. Rayfish then runs as a Linux peer named `<HOSTNAME>`, and the Mac logs in as Linux user `hello`.

B1. Get a WSL 2 distro you can enter as root:

```powershell
wsl -l -v
wsl -d <distro> -u root -- sh -c 'id; uname -r; ls -l /dev/net/tun; ps -p 1 -o comm='
```

- No distro: `wsl --install -d Ubuntu --no-launch`, then make it usable as root (for example `ubuntu.exe install --root`). If that needs elevation, go to Path C.
- Version 1 distro: `wsl --set-version <distro> 2` (needs elevation: Path C).
- PID 1 is not `systemd`: as root, write `/etc/wsl.conf` with `[boot]` / `systemd=true`, run `wsl --terminate <distro>` and check again. `ray up` needs systemd, OpenRC or SysV init.
- `/dev/net/tun` must exist.

B2. Keep the distro running while the Mac tests (WSL stops idle distros):

```powershell
Start-Process wsl -ArgumentList '-d','<distro>','-u','root','--','sleep','infinity' -WindowStyle Hidden
```

B3. Install Rayfish, the SFTP server and the login user, as root inside the distro:

```powershell
wsl -d <distro> -u root -- bash -lc '
  set -e
  apt-get update && apt-get install -y --no-install-recommends curl ca-certificates openssh-sftp-server
  curl -fsSL https://rayfish.xyz/install.sh | RAY_VERSION=v0.5.21 sh
  ray up
  ray --version
  id hello || useradd -m -s /bin/bash hello
  echo "hello from <HOSTNAME>" > /home/hello/nestwork-test.txt
  chown hello:hello /home/hello/nestwork-test.txt
'
```

On a non-Debian distro use its package manager; the SFTP package is usually `openssh` or `openssh-sftp-server`.

B4. Join and turn on SSH, as root inside the distro:

```powershell
wsl -d <distro> -u root -- bash -lc 'ray join --hostname <HOSTNAME> <invite-code>'
wsl -d <distro> -u root -- bash -lc '
  ray status
  ray ssh on
  ray ssh allow home mac -u <WINDOWS_USER>
  ray ssh show
  ping -6 -c 3 <MAC_MESH_IPV6>
'
```

## Path C: nothing works without admin

Stop and report the step 1 facts and the exact error that blocked each path. Someone with admin rights must then run [windows-peer-setup.md](windows-peer-setup.md) once, or enable WSL.

## Report back to the user

```
HOSTNAME:            <win1 / win2>
Path used:           A (native) / B (WSL: <distro>, WSL version, systemd yes/no) / C (blocked)
Login user for Mac:  <windows-user> (A) / hello (B)
Step 1 facts:        <admin group yes/no, EnableLUA, ConsentPromptBehaviorAdmin, WSL status>
ray --version:       <...>
SFTP server:         present / missing
ray status:          <paste>
ray ssh show:        <paste>
ping Mac IPv6:       ok / failed (<error>)
Errors:              <none / exact text>
```

## Later: cleanup (only when the user says the tests are finished)

Path A: `ray ssh deny home mac; ray ssh off`. Path B: the same commands inside the distro, then stop the hidden `sleep infinity` with `wsl --terminate <distro>`.
