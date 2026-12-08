# Nestwork: install, update or start Rayfish 0.5.21 on Windows x64, or give an
# account control of it. Runs elevated, after one UAC prompt: install.ps1
# -WithRayfish (and later the Nestwork app) starts
#   powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand <base64>
# where the base64 holds exactly: & { <this text> } '<SID>' '<mode>'.
# Arguments: <SID> <install|update|grant|start>. Nothing else reaches it: every
# value below is fixed, and nothing reads the environment, a file of the
# caller or a Rayfish reply.
# Exit codes: 0 done; 10 the download does not match the pin; 11 unsafe setup
# folder; 12 download failed; 13 Rayfish did not start; 14 set-operator
# failed; 16 Rayfish not installed; 17 bad arguments; 18 not 64-bit Windows
# x64; 20 install failed; 21 not elevated; 22 no account has that SID.
param([string]$Sid, [string]$Mode)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$RayVersion = '0.5.21'
$MsiUrl = 'https://github.com/rayfish/rayfish/releases/download/v0.5.21/ray-windows-x86_64.msi'
$MsiSha256 = 'addfd26108a8e2bd9f8931e3a0956e50ed465d1727b967fddd26e32717a13d50'
$SetupParent = Join-Path -Path ([Environment]::GetFolderPath('CommonApplicationData')) -ChildPath 'Nestwork'
$RayExe = Join-Path -Path ([Environment]::GetFolderPath('ProgramFiles')) -ChildPath 'Rayfish\ray.exe'
$Msiexec = Join-Path -Path ([Environment]::SystemDirectory) -ChildPath 'msiexec.exe'
$ServiceName = 'rayfish'
$Elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$X64 = [Environment]::Is64BitProcess -and ([string][Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'X64')
# -- end of constants --
$SystemSid = 'S-1-5-18'
$AdminsSid = 'S-1-5-32-544'
# The download folder, made by Install-Rayfish, removed at the end.
$Work = Join-Path -Path (Join-Path -Path $SetupParent -ChildPath 'setup') -ChildPath ([Guid]::NewGuid().ToString('N'))

function Show-SetupLine([string]$Text) {
    Write-Host "nestwork-setup: $Text"
}

function Exit-Setup([int]$Code, [string]$Text) {
    Show-SetupLine $Text
    exit $Code
}

# Owner Administrators; protected DACL: SYSTEM and Administrators, full
# control, inherited by everything inside; nothing else.
function Get-AdminOnlySecurity {
    $sec = New-Object -TypeName System.Security.AccessControl.DirectorySecurity
    $sec.SetAccessRuleProtection($true, $false)
    foreach ($s in @($SystemSid, $AdminsSid)) {
        $id = New-Object -TypeName System.Security.Principal.SecurityIdentifier -ArgumentList $s
        $rule = New-Object -TypeName System.Security.AccessControl.FileSystemAccessRule -ArgumentList $id, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow'
        $sec.AddAccessRule($rule)
    }
    $sec.SetOwner((New-Object -TypeName System.Security.Principal.SecurityIdentifier -ArgumentList $AdminsSid))
    $sec
}

# A folder only SYSTEM and Administrators can change: created if missing; an
# existing one must be a plain folder (no link) owned by SYSTEM or
# Administrators. Then it gets the admin-only permissions.
function Use-AdminFolder([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) {
        $null = New-Item -ItemType Directory -Path $Path
    }
    $item = Get-Item -LiteralPath $Path -Force
    if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Exit-Setup 11 "$Path is not a plain folder; delete it and try again"
    }
    $owner = (Get-Acl -LiteralPath $Path).GetOwner([Security.Principal.SecurityIdentifier]).Value
    if ($owner -cne $SystemSid -and $owner -cne $AdminsSid) {
        Exit-Setup 11 "$Path is not owned by Administrators or SYSTEM; delete it and try again"
    }
    Set-Acl -LiteralPath $Path -AclObject (Get-AdminOnlySecurity)
}

# Runs a program, waits at most Seconds, returns its exit code (-1: still
# running at the deadline).
function Invoke-Program([string]$FilePath, [string[]]$Arguments, [int]$Seconds) {
    $p = Start-Process -FilePath $FilePath -ArgumentList $Arguments -NoNewWindow -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit($Seconds * 1000)) {
        return -1
    }
    $p.ExitCode
}

function Wait-RayfishRunning {
    for ($i = 0; $i -lt 30; $i++) {
        $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
        if ($null -ne $svc -and [string]$svc.Status -eq 'Running') {
            return
        }
        Start-Sleep -Seconds 1
    }
    Exit-Setup 13 'Rayfish did not start; see Event Viewer, Windows Logs, Application'
}

function Grant-Operator([string]$Account) {
    if (-not (Test-Path -LiteralPath $RayExe -PathType Leaf)) {
        Exit-Setup 16 "Rayfish is not installed ($RayExe is missing)"
    }
    # The account goes in double quotes: it may hold spaces; it holds no quote
    # and no backslash at its end (checked).
    $rc = Invoke-Program -FilePath $RayExe -Arguments @('set-operator', "`"$Account`"") -Seconds 120
    if ($rc -ne 0) {
        Exit-Setup 14 "Rayfish runs, but giving $Account access to it failed (ray set-operator: exit $rc)"
    }
}

function Install-Rayfish([string]$Account) {
    $setup = Join-Path -Path $SetupParent -ChildPath 'setup'
    Use-AdminFolder $SetupParent
    Use-AdminFolder $setup
    $null = New-Item -ItemType Directory -Path $Work
    Set-Acl -LiteralPath $Work -AclObject (Get-AdminOnlySecurity)
    $msi = Join-Path -Path $Work -ChildPath 'ray-windows-x86_64.msi'
    Show-SetupLine "downloading Rayfish $RayVersion"
    try {
        Invoke-WebRequest -Uri $MsiUrl -OutFile $msi -UseBasicParsing -TimeoutSec 300
    } catch {
        Exit-Setup 12 'downloading Rayfish failed; nothing was installed. Check the network connection and try again'
    }
    $sum = (Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($sum -cne $MsiSha256) {
        Exit-Setup 10 'the Rayfish download does not match the pinned SHA-256; nothing was installed'
    }
    Show-SetupLine "installing Rayfish $RayVersion"
    $log = Join-Path -Path $Work -ChildPath 'msiexec.log'
    $rc = Invoke-Program -FilePath $Msiexec -Arguments @('/i', "`"$msi`"", '/qn', '/norestart', '/l*v', "`"$log`"") -Seconds 900
    # 3010: installed, a restart finishes it.
    if ($rc -ne 0 -and $rc -ne 3010) {
        Exit-Setup 20 "the Rayfish installer failed (msiexec: exit $rc)"
    }
    Grant-Operator $Account
    Wait-RayfishRunning
}

if (-not $Elevated) {
    Exit-Setup 21 'this script must run as administrator'
}
if (-not $X64) {
    Exit-Setup 18 'Rayfish for Windows is installed here only on 64-bit Windows x64'
}
if ($Sid -cnotmatch '^S-1-5-21-[0-9]{1,10}-[0-9]{1,10}-[0-9]{1,10}-[0-9]{1,10}\z') {
    Exit-Setup 17 'the account SID is not a local or domain user SID'
}
if (@('install', 'update', 'grant', 'start') -cnotcontains $Mode) {
    Exit-Setup 17 'unknown mode'
}
try {
    $account = (New-Object -TypeName System.Security.Principal.SecurityIdentifier -ArgumentList $Sid).Translate([Security.Principal.NTAccount]).Value
} catch {
    Exit-Setup 22 "no account on this computer has the SID $Sid"
}
if ($account -cnotmatch '^[^\\"\x00-\x1f]{1,256}\\[^\\"\x00-\x1f]{1,256}\z') {
    Exit-Setup 22 "the account of $Sid has a name this script does not pass on"
}
try {
    switch ($Mode) {
        'grant' { Grant-Operator $account }
        'start' {
            if ($null -eq (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) {
                Exit-Setup 16 'Rayfish is not installed (no rayfish service)'
            }
            Start-Service -Name $ServiceName
            Wait-RayfishRunning
        }
        default { Install-Rayfish $account }
    }
} catch {
    Exit-Setup 20 "Rayfish setup failed: $($_.Exception.Message)"
} finally {
    if (Test-Path -LiteralPath $Work) {
        Remove-Item -LiteralPath $Work -Recurse -Force
    }
}
Show-SetupLine 'done'
exit 0
