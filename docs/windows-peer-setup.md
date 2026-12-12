# Windows peer setup (for the agent on the Windows machine)

> Past record (2026-12-07). It says Nestwork does not run on Windows; today it does: `install.ps1` installs the command and engine (v0.2.0) and the tray app (v0.2.3), and `install.ps1 -WithRayfish` installs Rayfish ([install.md §9](install.md#9-windows-installps1)).

This sets up one Windows machine as a Rayfish v0.5.21 peer, with its mesh SSH server and the OpenSSH SFTP helper, so a Mac can test `nestwork` against it.

Do the steps in order and keep each output for the report (step 8). If a step fails, stop and report the exact error. Do not try other installers, versions or workarounds.

Ask the Mac user for:

| Value | Example | Used in |
|---|---|---|
| `HOSTNAME` for this machine | `win1` (second machine: `win2`) | step 5 check |
| Invite code | one long code, single use | step 5 |
| Network name | `home` | steps 5, 6 |
| Mac's name on the network | `mac` | step 6 |

Rules:
- Run every command in PowerShell as Administrator.
- The invite code is a secret. Use it once in step 5. Never write it into a file or the report.
- Do not stop, start or reconfigure the Windows `sshd` service. The user may need it to reach this machine.

## 1. Check the shell

```powershell
([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$env:PROCESSOR_ARCHITECTURE
whoami
[Environment]::OSVersion.VersionString
```

Expect `True`, then `AMD64` or `ARM64`, then `<computer>\<user>`. The `<user>` part is `WINDOWS_USER` below.
If the first line is `False`, run `net localgroup Administrators`, report it and stop. The user must restart the session elevated ("Run as administrator" on the desktop; over OpenSSH, log in as a member of Administrators).
If `whoami` starts with a domain or `AzureAD\`, report it: Rayfish mesh SSH supports local accounts only.

## 2. Install Rayfish v0.5.21 (pinned; not "latest")

```powershell
$env:RAY_VERSION = 'v0.5.21'
irm https://rayfish.xyz/install.ps1 | iex
```

On AMD64 the script runs the MSI, which registers and starts the Rayfish service and adds `ray` to PATH. On ARM64 it only places `ray.exe`; run `ray install` to register and start the service.

In a new Administrator PowerShell (for the new PATH):

```powershell
ray --version
ray status
Get-Service *rayfish* | Format-Table Name, Status, StartType
```

Expect version `0.5.21`, an answer from `ray status` (no networks yet is fine), and the service `Running`.

## 3. Install the OpenSSH SFTP helper (file browsing from the Mac)

Rayfish looks for `C:\Windows\System32\OpenSSH\sftp-server.exe`, which comes with the OpenSSH Server capability.

```powershell
Test-Path "$env:windir\System32\OpenSSH\sftp-server.exe"
```

If `False`:

```powershell
Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0
Test-Path "$env:windir\System32\OpenSSH\sftp-server.exe"
```

Expect `True`. Do not start `sshd`: Rayfish runs its own SSH server.

## 4. Wait for the invite code

Tell the Mac user: "Rayfish 0.5.21 installed, ready for the invite code for `<HOSTNAME>`." Go on when you have it.

## 5. Join the network

```powershell
ray join --hostname <HOSTNAME> <invite-code>
ray status
```

Expect network `home`, this machine as `<HOSTNAME>`, and `mac` as a peer. Then:

```powershell
ping -6 -n 3 mac.home.ray
```

Expect replies (a first timeout is fine). Report this machine's mesh IPv6 from `ray status`.

## 6. Turn on mesh SSH and let the Mac log in

```powershell
ray ssh on
ray ssh allow home mac -u <WINDOWS_USER>
ray ssh show
```

Expect the server on, with `mac` allowed as `<WINDOWS_USER>` on `home`. Naming an administrator with `-u` is correct; only the `*` wildcard has special admin rules. Do not use `-u '*'`.

## 7. Prepare one test file

```powershell
Set-Content -Path "$HOME\nestwork-test.txt" -Value "hello from <HOSTNAME>"
$HOME
```

## 8. Report back to the Mac user

Fill in and send this block (no invite code):

```
HOSTNAME:            <win1 / win2>
WINDOWS_USER:        <user from whoami>
Account type:        local / domain / AzureAD
Architecture:        AMD64 / ARM64
Windows version:     <step 1>
ray --version:       <step 2>
Service status:      <step 2>
sftp-server.exe:     True / False
ray status:          <paste>
ping mac.home.ray:   ok / failed (<error>)
ray ssh show:        <paste>
Home folder:         <step 7 $HOME>
Errors:              <none / exact text>
```

## Later: cleanup (only when the Mac user says the tests are finished)

```powershell
ray ssh deny home mac
ray ssh off
```

Leave Rayfish installed unless told otherwise.
