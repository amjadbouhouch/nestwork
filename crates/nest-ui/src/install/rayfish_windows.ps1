# Nestwork: install, update or start Rayfish 0.5.21 on Windows x64, or give an
# account control of it; then add the Windows Firewall rule that lets the mesh
# in. Runs elevated, after one UAC prompt: install.ps1 -WithRayfish (and later
# the Nestwork app) starts
#   powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand <base64>
# where the base64 holds exactly:
#   & { <this text> } '<SID>' '<mode>' { <rule> }
# Arguments: <SID> <install|update|grant|start>, and <rule>: the fixed text of
# nest-core's host_fw::WINDOWS_RULE_SCRIPT (rule Nestwork-Mesh-In), copied in
# at release time like this script. Every other value is fixed.
# Closed to the calling account: modules (PSModulePath is set to
# $PSHOME\Modules before the first command, so no module of the user's loads),
# PATH (set to System32 and $PSHOME before the first command, so no program
# or script is found by name in a user folder), the profile (-NoProfile), the
# current folder and %TEMP% (every path below is absolute and fixed).
# Not closed: a UAC prompt for the user's own account (admin approval mode) is
# not a security boundary to Microsoft, and the user's registry environment
# still reaches this process (COR_PROFILER, for one, loads code into it).
# Exit codes: 0 done; 10 the download does not match the pin; 11 unsafe setup
# folder; 12 download failed or took too long; 13 Rayfish did not start;
# 14 set-operator failed; 15 unexpected error; 16 Rayfish not installed;
# 17 bad arguments; 18 not 64-bit Windows x64; 19 msiexec still running at
# its deadline; 20 msiexec failed; 21 not elevated; 22 no account has that SID;
# 23 Rayfish is done but the firewall rule failed.
param([string]$Sid, [string]$Mode, [scriptblock]$Rule)
$env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')
$env:Path = [Environment]::SystemDirectory + ';' + $PSHOME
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
$Sc = Join-Path -Path ([Environment]::SystemDirectory) -ChildPath 'sc.exe'
$ServiceName = 'rayfish'
# A local, domain or Microsoft Entra ID user; install.ps1 checks the same.
$SidPattern = '^S-1-(5-21|12-1)-[0-9]{1,10}-[0-9]{1,10}-[0-9]{1,10}-[0-9]{1,10}\z'
# DOMAIN\name (AzureAD\name for Entra ID): no quote, no control character.
$AccountPattern = '^[^\\"\x00-\x1f]{1,256}\\[^\\"\x00-\x1f]{1,256}\z'
# Time limits. Their sum (23 minutes) stays well under the 30 minutes
# install.ps1 waits for this script (scripts/install-test.ps1 checks it).
$DownloadSeconds = 300
$MsiSeconds = 900
$OperatorSeconds = 120
$StartSeconds = 30
$ServiceSeconds = 30
$Elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$X64 = [Environment]::Is64BitProcess -and ([string][Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'X64')
# -- end of constants --
$SystemSid = 'S-1-5-18'
$AdminsSid = 'S-1-5-32-544'
$Setup = Join-Path -Path $SetupParent -ChildPath 'setup'
# msiexec's log: kept after a failed install, deleted after a good one.
$MsiLog = Join-Path -Path $Setup -ChildPath 'msiexec.log'
# This run's download folder; removed at the end (a later run removes one a
# still-running msiexec kept open).
$Work = Join-Path -Path $Setup -ChildPath ([Guid]::NewGuid().ToString('N'))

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
# running at the deadline; it is left running).
function Invoke-Program([string]$FilePath, [string[]]$Arguments, [int]$Seconds) {
    $p = Start-Process -FilePath $FilePath -ArgumentList $Arguments -NoNewWindow -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit($Seconds * 1000)) {
        return -1
    }
    $p.ExitCode
}

# Downloads MsiUrl to Path within DownloadSeconds in all (connecting, headers
# and body): true when it arrived whole.
function Save-Msi([string]$Path) {
    Add-Type -AssemblyName System.Net.Http
    $client = New-Object -TypeName System.Net.Http.HttpClient
    $client.Timeout = [Threading.Timeout]::InfiniteTimeSpan
    $file = $null
    $response = $null
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds($DownloadSeconds)
        $get = $client.GetAsync($MsiUrl, [Net.Http.HttpCompletionOption]::ResponseHeadersRead)
        if (-not $get.Wait($DownloadSeconds * 1000)) {
            return $false
        }
        $response = $get.Result
        if (-not $response.IsSuccessStatusCode) {
            return $false
        }
        $file = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        $copy = $response.Content.CopyToAsync($file)
        $left = [int][Math]::Max(0, ($deadline - [DateTime]::UtcNow).TotalMilliseconds)
        return $copy.Wait($left)
    } catch {
        return $false
    } finally {
        # A copy still running at the deadline fails once its file and the
        # response stream are closed here; this script exits (12) right after.
        if ($null -ne $response) {
            $response.Dispose()
        }
        if ($null -ne $file) {
            $file.Dispose()
        }
        $client.Dispose()
    }
}

function Wait-RayfishRunning {
    for ($i = 0; $i -lt $ServiceSeconds; $i++) {
        $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
        if ($null -ne $svc -and [string]$svc.Status -eq 'Running') {
            return
        }
        Start-Sleep -Seconds 1
    }
    Exit-Setup 13 'Rayfish did not start; see Event Viewer, Windows Logs, System'
}

function Grant-Operator([string]$Account) {
    if (-not (Test-Path -LiteralPath $RayExe -PathType Leaf)) {
        Exit-Setup 16 "Rayfish is not installed ($RayExe is missing)"
    }
    # The account goes in double quotes: it may hold spaces; it holds no quote
    # and no backslash at its end (checked).
    $rc = Invoke-Program -FilePath $RayExe -Arguments @('set-operator', "`"$Account`"") -Seconds $OperatorSeconds
    if ($rc -ne 0) {
        Exit-Setup 14 "giving $Account access to Rayfish failed (ray set-operator: exit $rc)"
    }
}

function Install-Rayfish([string]$Account) {
    Use-AdminFolder $SetupParent
    Use-AdminFolder $Setup
    # Download folders an earlier run could not remove.
    foreach ($old in @(Get-ChildItem -LiteralPath $Setup -Directory -Force)) {
        try {
            Remove-Item -LiteralPath $old.FullName -Recurse -Force
        } catch {
            Show-SetupLine "could not remove $($old.FullName) ($($_.Exception.Message))"
        }
    }
    $null = New-Item -ItemType Directory -Path $Work
    Set-Acl -LiteralPath $Work -AclObject (Get-AdminOnlySecurity)
    $msi = Join-Path -Path $Work -ChildPath 'ray-windows-x86_64.msi'
    Show-SetupLine "downloading Rayfish $RayVersion"
    if (-not (Save-Msi $msi)) {
        Exit-Setup 12 "downloading Rayfish failed or took more than $DownloadSeconds seconds; nothing was installed"
    }
    $sum = (Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($sum -cne $MsiSha256) {
        Exit-Setup 10 'the Rayfish download does not match the pinned SHA-256; nothing was installed'
    }
    Show-SetupLine "installing Rayfish $RayVersion"
    if (Test-Path -LiteralPath $MsiLog) {
        Remove-Item -LiteralPath $MsiLog -Force
    }
    $rc = Invoke-Program -FilePath $Msiexec -Arguments @('/i', "`"$msi`"", '/qn', '/norestart', '/l*v', "`"$MsiLog`"") -Seconds $MsiSeconds
    if ($rc -eq -1) {
        Exit-Setup 19 "the Rayfish installer (msiexec) was still running after $MsiSeconds seconds; its log is $MsiLog"
    }
    # 3010: installed, a restart finishes it.
    if ($rc -ne 0 -and $rc -ne 3010) {
        Exit-Setup 20 "the Rayfish installer failed (msiexec: exit $rc); its log is $MsiLog"
    }
    Grant-Operator $Account
    Wait-RayfishRunning
    Remove-Item -LiteralPath $MsiLog -Force -ErrorAction SilentlyContinue
}

if (-not $Elevated) {
    Exit-Setup 21 'this script must run as administrator'
}
if (-not $X64) {
    Exit-Setup 18 'Rayfish for Windows is installed here only on 64-bit Windows x64'
}
if ($Sid -cnotmatch $SidPattern) {
    Exit-Setup 17 'the account SID is not a local, domain or Microsoft Entra ID user SID'
}
if (@('install', 'update', 'grant', 'start') -cnotcontains $Mode) {
    Exit-Setup 17 'unknown mode'
}
if ($null -eq $Rule) {
    Exit-Setup 17 'no firewall rule script'
}
try {
    $account = (New-Object -TypeName System.Security.Principal.SecurityIdentifier -ArgumentList $Sid).Translate([Security.Principal.NTAccount]).Value
} catch {
    Exit-Setup 22 "no account on this computer has the SID $Sid"
}
if ($account -cnotmatch $AccountPattern) {
    Exit-Setup 22 "the account of $Sid has a name this script does not pass on"
}
try {
    switch ($Mode) {
        'grant' { Grant-Operator $account }
        'start' {
            if ($null -eq (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) {
                Exit-Setup 16 'Rayfish is not installed (no rayfish service)'
            }
            # sc.exe asks the service to start and returns (within
            # StartSeconds); Wait-RayfishRunning then waits at most
            # ServiceSeconds. Start-Service would wait without a limit on a
            # service stuck in "start pending".
            $null = Invoke-Program -FilePath $Sc -Arguments @('start', $ServiceName) -Seconds $StartSeconds
            Wait-RayfishRunning
        }
        default { Install-Rayfish $account }
    }
} catch {
    Exit-Setup 15 "Rayfish setup stopped: $($_.Exception.Message)"
} finally {
    # Never changes the exit code: a folder msiexec still holds stays, and the
    # next run removes it.
    try {
        if (Test-Path -LiteralPath $Work) {
            Remove-Item -LiteralPath $Work -Recurse -Force
        }
    } catch {
        Show-SetupLine "could not remove $Work ($($_.Exception.Message))"
    }
}
Show-SetupLine 'Rayfish is set up'
# Only after Rayfish is set up; its result above stands whatever this does.
try {
    & $Rule
} catch {
    Exit-Setup 23 "the Windows Firewall rule Nestwork-Mesh-In was not added: $($_.Exception.Message)"
}
Show-SetupLine 'the Windows Firewall rule Nestwork-Mesh-In lets your machines in'
exit 0
