# Windows peer setup (for the agent on the Windows machine)

You are setting up **one Windows machine** as a Rayfish peer, so a Mac can test
`nestwork` against it. `nestwork` itself does **not** run on Windows (out of scope for v1);
this machine only needs **Rayfish v0.5.21**, its mesh SSH server and the OpenSSH SFTP helper.

Do only the steps below, in order. After each step, keep its output for the report (step 8).
If a step fails, stop and report the exact error. Do not try other installers, versions or workarounds.

Values you get from the Mac user (ask for them if not given):

| Value | Example | Used in |
|---|---|---|
| `HOSTNAME` for this machine | `win1` (second machine: `win2`) | step 5 check |
| Invite code | one long code, single use | step 5 |
| Network name | `home` | steps 5, 6 |
| Mac's name on the network | `mac` | step 6 |

Rules:
- All commands are **PowerShell**, run **as Administrator**.
- The invite code is a secret: use it once in step 5, do not write it into files or the report.
- Do not stop, start or reconfigure the Windows `sshd` service. The user may use it to reach this machine.

## 1. Check the shell

```powershell
([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$env:PROCESSOR_ARCHITECTURE
whoami
[Environment]::OSVersion.VersionString
```

Expect: `True`; `AMD64` or `ARM64`; `whoami` prints `<computer>\<user>`.
If the first line is `False`, also run `net localgroup Administrators` and report it, then stop.
The user must restart this session elevated: from the desktop, "Run as administrator";
over OpenSSH, log in as a member of Administrators (Windows OpenSSH gives those an elevated session).
If `whoami` starts with a domain or `AzureAD\`, report it: Rayfish mesh SSH supports **local accounts only**.
Note the `<user>` part: it is `WINDOWS_USER` below.

## 2. Install Rayfish v0.5.21 (pinned; not "latest")

```powershell
$env:RAY_VERSION = 'v0.5.21'
irm https://rayfish.xyz/install.ps1 | iex
```

- AMD64: the script runs the MSI; it registers and starts the Rayfish service and adds `ray` to PATH.
- ARM64: the script only places `ray.exe`; then run `ray install` to register and start the service.

Open a **new** Administrator PowerShell (to pick up PATH), then:

```powershell
ray --version
ray status
Get-Service *rayfish* | Format-Table Name, Status, StartType
```

Expect: version `0.5.21`; `ray status` answers (no networks yet is fine); the service is `Running`.

## 3. Install the OpenSSH SFTP helper (file browsing from the Mac)

Rayfish looks for `C:\Windows\System32\OpenSSH\sftp-server.exe`. It ships with the OpenSSH Server capability.

```powershell
Test-Path "$env:windir\System32\OpenSSH\sftp-server.exe"
```

If `False`:

```powershell
Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0
Test-Path "$env:windir\System32\OpenSSH\sftp-server.exe"
```

Expect: `True`. Do not start the `sshd` service for this; Rayfish runs its own SSH server.

## 4. Wait for the invite code

Tell the Mac user: "Rayfish 0.5.21 installed, ready for the invite code for `<HOSTNAME>`."
Continue when you have the code.

## 5. Join the network

```powershell
ray join --hostname <HOSTNAME> <invite-code>
ray status
```

Expect: `ray status` lists network `home`, this machine named `<HOSTNAME>`, and the Mac (`mac`) as a peer.
Then check the Mac is reachable:

```powershell
ping -6 -n 3 mac.home.ray
```

Expect: replies (a timeout on the first one is fine). Report the mesh IPv6 address `ray status` shows for this machine.

## 6. Turn on mesh SSH and let the Mac log in

```powershell
ray ssh on
ray ssh allow home mac -u <WINDOWS_USER>
ray ssh show
```

Expect: `ray ssh show` says the server is on and lists `mac` allowed as `<WINDOWS_USER>` on `home`.
If `<WINDOWS_USER>` is an administrator, naming it with `-u` is correct (only the `*` wildcard has special admin rules).
Do **not** use `-u '*'`.

## 7. Prepare one test file

```powershell
Set-Content -Path "$HOME\nestwork-test.txt" -Value "hello from <HOSTNAME>"
$HOME
```

## 8. Report back to the Mac user

Send this block, filled in (no invite code):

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
