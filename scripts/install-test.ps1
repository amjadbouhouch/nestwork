# Tests for install.ps1 (scripts/install.ps1.in, plan-xplat X-W5) and the
# elevated Rayfish script (crates/nest-ui/src/install/rayfish_windows.ps1).
# Windows only, offline, no administrator rights; never the real user PATH,
# profile, services, firewall or Rayfish, and never a UAC prompt:
# - fake nestwork.exe and nestwork-app.exe (three versions each) and ray.exe
#   builds are compiled here
#   (C# through Windows PowerShell's Add-Type and the .NET Framework
#   compiler); the Windows archives are packed by scripts/package-release.sh
#   and served from a file:/// folder;
# - installers are rendered by `release-steps.sh render-install-ps1-test`
#   (Git Bash), then their "system calls" block is swapped for $TestBlock
#   below: the user PATH lives in a file, and elevation, the SID and the
#   processor come from the case's state folder; the UAC launch and the
#   start of the tray app are logged, never made; Open at login's value
#   lives under a test key of its own, HKCU\Software\NestworkTest-<guid>
#   (the test block refuses any other key; never the Run key);
# - every case runs in a child PowerShell of the same edition as this script
#   with LOCALAPPDATA, APPDATA, USERPROFILE, TEMP and ProgramW6432 in a temp folder
#   whose names have spaces, and with Invoke-WebRequest, Start-Process,
#   Stop-Process, Get-Service, Start-Service, Get-Acl, Set-Acl, Start-Sleep
#   and Get/New/Set/Remove-NetFirewallRule shadowed by logging functions
#   ($Prelude; the firewall is a file in the case's state folder). The
#   shadowed Stop-Process stops only processes this script started, by pid;
# - L5's firewall rule scripts are read from nest-core's host_fw.rs as the
#   release job's examples print them (crates/nest-ui/src/install/tests.rs
#   checks that reading against the constants);
# Run by .github/workflows/ci.yml (windows job) under both shells:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/install-test.ps1
#   pwsh -NoProfile -File scripts/install-test.ps1
# NWT_BASH: Git Bash's bash.exe when it is not found next to git.exe. The
# production render is kept in target/install-ps1/install.ps1 for
# scripts/ps-lint.ps1.
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'test helpers that change only this run''s temp folder')]
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingPositionalParameters', '', Justification = 'calls to this file''s own test helpers')]
param()
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Root = Split-Path -Parent $PSScriptRoot
$Shell = (Get-Process -Id $PID).Path
$WinPs = Join-Path -Path ([Environment]::GetFolderPath('Windows')) -ChildPath 'System32\WindowsPowerShell\v1.0\powershell.exe'
$Template = Join-Path -Path $Root -ChildPath 'scripts\install.ps1.in'
$Elevated = Join-Path -Path $Root -ChildPath 'crates\nest-ui\src\install\rayfish_windows.ps1'
$ElevatedText = [IO.File]::ReadAllText($Elevated)
$V = '1.2.3'
$Old = '1.2.2'
$New = '1.3.0'
$Sid = 'S-1-5-21-1-2-3-1001'
$Tmp = Join-Path -Path ([IO.Path]::GetTempPath()) -ChildPath ('nwt-ps-' + [Guid]::NewGuid().ToString('N').Substring(0, 12))
$null = New-Item -ItemType Directory -Path $Tmp
$script:Tests = 0
$script:Started = @()
$script:RunKeys = @()
$script:Last = Get-Date

function Pass([string]$Name) {
    $script:Tests++
    $s = [int]((Get-Date) - $script:Last).TotalSeconds
    $script:Last = Get-Date
    Write-Output "ok - $Name (${s}s)"
}
function Fail([string]$Text) {
    throw "FAIL - $Text"
}
function Assert([bool]$Cond, [string]$Text) {
    if (-not $Cond) {
        Fail $Text
    }
}

# Output of a child process, with a deadline. Env: names to set ($null removes).
function Invoke-Child([string]$File, [string[]]$Arguments, [hashtable]$Env, [int]$Seconds) {
    $psi = New-Object -TypeName System.Diagnostics.ProcessStartInfo
    $psi.FileName = $File
    $psi.Arguments = ($Arguments | ForEach-Object { if ($_ -match '[\s"]') { '"' + $_.Replace('"', '\"') + '"' } else { $_ } }) -join ' '
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($k in @($psi.EnvironmentVariables.Keys)) {
        if ($k -like 'NESTWORK_*' -or $k -eq 'NEST_HOME' -or $k -like 'NWT_*') {
            $psi.EnvironmentVariables.Remove($k)
        }
    }
    if ($null -ne $Env) {
        foreach ($k in $Env.Keys) {
            if ($null -eq $Env[$k]) {
                $psi.EnvironmentVariables.Remove($k)
            } else {
                $psi.EnvironmentVariables[$k] = [string]$Env[$k]
            }
        }
    }
    $p = [Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync()
    $err = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($Seconds * 1000)) {
        $p.Kill()
        Fail "$File $($psi.Arguments) still running after $Seconds s"
    }
    $null = $out.Wait(10000)
    $null = $err.Wait(10000)
    [pscustomobject]@{ Code = $p.ExitCode; Out = ($out.Result + $err.Result) }
}

function Find-Bash {
    if ($env:NWT_BASH) {
        return $env:NWT_BASH
    }
    foreach ($git in @(Get-Command -Name git.exe -CommandType Application -ErrorAction SilentlyContinue)) {
        $dir = Split-Path -Parent $git.Source
        for ($i = 0; $i -lt 3 -and $dir; $i++) {
            $b = Join-Path -Path $dir -ChildPath 'bin\bash.exe'
            if (Test-Path -LiteralPath $b) {
                return $b
            }
            $dir = Split-Path -Parent $dir
        }
    }
    $b = Join-Path -Path $env:ProgramFiles -ChildPath 'Git\bin\bash.exe'
    if (Test-Path -LiteralPath $b) {
        return $b
    }
    Fail 'Git Bash not found (set NWT_BASH)'
}
$Bash = Find-Bash
function Get-Unix([string]$Path) {
    $Path.Replace('\', '/')
}
# Runs scripts/<name> under Git Bash.
function Invoke-Repo([string]$Name, [string[]]$Arguments) {
    $r = Invoke-Child -File $Bash -Arguments (@((Get-Unix (Join-Path -Path $Root -ChildPath "scripts\$Name"))) + $Arguments) -Env @{} -Seconds 120
    if ($r.Code -ne 0) {
        Fail "$Name $($Arguments -join ' '): exit $($r.Code): $($r.Out)"
    }
    $r.Out
}

function Write-Text([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, $Text, (New-Object -TypeName System.Text.UTF8Encoding -ArgumentList $true))
}
function Get-Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# --- Fixtures -------------------------------------------------------------------
$Fx = Join-Path -Path $Tmp -ChildPath 'fx'
$null = New-Item -ItemType Directory -Path $Fx
# Answer: how the ray fake answers `invite <net> list`, as Rayfish 0.5.21
# does. InviteList is not an open read (rf:src/daemon/ipc_dispatch.rs:15-42):
# 'deny' is a user who is not its operator (the refusal text is :142-145);
# 'operator' gets the daemon's error for a network it does not have
# (rf:src/daemon/mesh/invite.rs:161-166). The CLI prints either as an error
# block on stderr and exits 1 (rf:src/cli/status.rs:38-59). 'odd' is any
# other answer (here: a daemon that is not running).
$Fakes = @(
    @{ Exe = "nestwork-$Old.exe"; Line = "nestwork $Old"; Answer = 'operator' },
    @{ Exe = "nestwork-$V.exe"; Line = "nestwork $V"; Answer = 'operator' },
    @{ Exe = "nestwork-$New.exe"; Line = "nestwork $New"; Answer = 'operator' },
    @{ Exe = "nestwork-app-$Old.exe"; Line = "Nestwork $Old"; Answer = 'operator' },
    @{ Exe = "nestwork-app-$V.exe"; Line = "Nestwork $V"; Answer = 'operator' },
    @{ Exe = "nestwork-app-$New.exe"; Line = "Nestwork $New"; Answer = 'operator' },
    @{ Exe = 'ray-0.5.20.exe'; Line = 'ray 0.5.20 (00000000)'; Answer = 'operator' },
    @{ Exe = 'ray-0.5.21.exe'; Line = 'ray 0.5.21 (26b77034)'; Answer = 'operator' },
    @{ Exe = 'ray-0.5.21-noop.exe'; Line = 'ray 0.5.21 (26b77034)'; Answer = 'deny' },
    @{ Exe = 'ray-0.5.21-odd.exe'; Line = 'ray 0.5.21 (26b77034)'; Answer = 'odd' },
    @{ Exe = 'ray-0.6.0.exe'; Line = 'ray 0.6.0 (11111111)'; Answer = 'operator' },
    @{ Exe = 'ray-bad.exe'; Line = 'Rayfish, version unknown'; Answer = 'operator' }
)
$compile = "`$ErrorActionPreference = 'Stop'`n"
foreach ($f in $Fakes) {
    $src = @"
using System; using System.Threading;
public static class FakeProgram { static string Answer = "$($f.Answer)"; public static int Main(string[] a) {
  if (a.Length == 1 && a[0] == "--version") { Console.WriteLine("$($f.Line)"); return 0; }
  if (a.Length == 0 || (a.Length == 1 && (a[0] == "daemon" || a[0] == "shell" || a[0] == "--engine"))) { Thread.Sleep(300000); return 0; }
  if (a.Length == 3 && a[0] == "invite" && a[2] == "list") {
    if (Answer == "deny") { Console.Error.WriteLine("  x error\n    permission denied: this user is not authorized to control rayfish.\n    Grant access from an Administrator terminal with: ray set-operator <user>"); return 1; }
    if (Answer == "odd") { Console.Error.WriteLine("  x rayfish daemon is not running"); return 1; }
    Console.Error.WriteLine("  x error\n    network '" + a[1] + "' not active"); return 1; }
  return 2; } }
"@
    $cs = Join-Path -Path $Fx -ChildPath ($f.Exe + '.cs')
    Write-Text $cs $src
    $compile += "Add-Type -TypeDefinition ([IO.File]::ReadAllText('$cs')) -OutputAssembly '$(Join-Path -Path $Fx -ChildPath $f.Exe)' -OutputType ConsoleApplication`n"
}
# A one-file HTTP server on 127.0.0.1 (no firewall prompt for loopback) for
# the elevated script's download: http-server.exe <port file> <body> fast|slow.
# slow sends one byte a second.
$serverSrc = @'
using System; using System.IO; using System.Net; using System.Net.Sockets; using System.Text; using System.Threading;
public static class FakeServer { public static int Main(string[] a) {
  var l = new TcpListener(IPAddress.Loopback, 0); l.Start();
  File.WriteAllText(a[0], ((IPEndPoint)l.LocalEndpoint).Port.ToString());
  byte[] body = File.ReadAllBytes(a[1]); bool slow = a[2] == "slow";
  while (true) { using (var c = l.AcceptTcpClient()) { try {
    var s = c.GetStream(); var buf = new byte[4096]; var req = new StringBuilder();
    while (!req.ToString().Contains("\r\n\r\n")) { int n = s.Read(buf, 0, buf.Length); if (n <= 0) break; req.Append(Encoding.ASCII.GetString(buf, 0, n)); }
    var h = Encoding.ASCII.GetBytes("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: " + body.Length + "\r\nConnection: close\r\n\r\n");
    s.Write(h, 0, h.Length);
    if (slow) { for (int i = 0; i < body.Length; i++) { s.WriteByte(body[i]); s.Flush(); Thread.Sleep(1000); } }
    else { s.Write(body, 0, body.Length); }
  } catch (Exception) { } } } } }
'@
$cs = Join-Path -Path $Fx -ChildPath 'http-server.cs'
Write-Text $cs $serverSrc
$compile += "Add-Type -TypeDefinition ([IO.File]::ReadAllText('$cs')) -OutputAssembly '$(Join-Path -Path $Fx -ChildPath 'http-server.exe')' -OutputType ConsoleApplication`n"
$compileFile = Join-Path -Path $Fx -ChildPath 'compile.ps1'
Write-Text $compileFile $compile
# Windows PowerShell 5.1 compiles (pwsh's Add-Type writes no executables).
$r = Invoke-Child -File $WinPs -Arguments @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $compileFile) -Env @{ PSModulePath = $null } -Seconds 300
Assert ($r.Code -eq 0) "compiling the fake programs: $($r.Out)"
foreach ($f in $Fakes) {
    $r = Invoke-Child -File (Join-Path -Path $Fx -ChildPath $f.Exe) -Arguments @('--version') -Env @{} -Seconds 30
    Assert ($r.Out.Trim() -ceq $f.Line) "fake $($f.Exe) prints '$($r.Out)'"
}
Write-Text (Join-Path -Path $Fx -ChildPath 'notices.html') "<html></html>`n"

# Release folders: srv\v<version>\ with the Windows zip and the four other
# archive names (install.ps1 renders from the Windows one only).
$Srv = Join-Path -Path $Tmp -ChildPath 'srv'
foreach ($ver in @($Old, $V, $New)) {
    $d = Join-Path -Path $Srv -ChildPath "v$ver"
    $null = New-Item -ItemType Directory -Path $d -Force
    $null = Invoke-Repo 'package-release.sh' @('--platform', 'windows-x86_64', '--version', $ver, '--cli', (Get-Unix (Join-Path -Path $Fx -ChildPath "nestwork-$ver.exe")), '--app', (Get-Unix (Join-Path -Path $Fx -ChildPath "nestwork-app-$ver.exe")), '--notices', (Get-Unix (Join-Path -Path $Fx -ChildPath 'notices.html')), '--out', (Get-Unix $d))
    foreach ($p in @('macos-arm64', 'macos-x86_64', 'linux-x86_64', 'linux-aarch64')) {
        Write-Text (Join-Path -Path $d -ChildPath "nestwork-v$ver-$p.tar.gz") $p
    }
}
# A copy whose Windows archive is not the one the installer's hash names.
$Bad = Join-Path -Path $Tmp -ChildPath 'srv-bad'
Copy-Item -LiteralPath $Srv -Destination $Bad -Recurse
$badZip = Join-Path -Path $Bad -ChildPath "v$V\nestwork-v$V-windows-x86_64.zip"
[IO.File]::AppendAllText($badZip, 'tampered')

$MsiPin = ([regex]::Match($ElevatedText, "(?m)^\`$MsiSha256 = '([0-9a-f]{64})'$")).Groups[1].Value
$RayVer = ([regex]::Match($ElevatedText, "(?m)^\`$RayVersion = '([0-9.]+)'$")).Groups[1].Value
Assert ($MsiPin -ne '' -and $RayVer -eq '0.5.21') 'elevated script pin and version'
$Pins = Join-Path -Path $Fx -ChildPath 'pins.txt'
Write-Text $Pins "ray-macos-aarch64 aaac175f41ab7bf7290508676cd6cf9f9b1dac4382f942d3cceab914818ba9fb`nray-windows-x86_64.msi $MsiPin`n"
[IO.File]::WriteAllText($Pins, [IO.File]::ReadAllText($Pins).TrimStart([char]0xFEFF), [Text.Encoding]::ASCII)

# L5's WINDOWS_RULE_SCRIPT and WINDOWS_RULE_REMOVE: the lines between
# `pub const NAME: &str = "\` and `";` of host_fw.rs.
$HostFwLines = [IO.File]::ReadAllText((Join-Path -Path $Root -ChildPath 'crates\nest-core\src\services\host_fw.rs')).Replace("`r`n", "`n").Split("`n")
function Read-RuleConst([string]$Name) {
    $i = [array]::IndexOf($HostFwLines, "pub const ${Name}: &str = `"\")
    Assert ($i -ge 0) "host_fw.rs has no $Name"
    $text = ''
    for ($j = $i + 1; $HostFwLines[$j] -cne '";'; $j++) {
        $text += $HostFwLines[$j] + "`n"
    }
    $text
}
$RuleText = Read-RuleConst 'WINDOWS_RULE_SCRIPT'
$UnruleText = Read-RuleConst 'WINDOWS_RULE_REMOVE'
Assert ($RuleText.StartsWith("& {`n") -and $UnruleText.Contains('Remove-NetFirewallRule')) 'L5 rule scripts'
$RuleFile = Join-Path -Path $Fx -ChildPath 'rule-add.ps1'
$UnruleFile = Join-Path -Path $Fx -ChildPath 'rule-remove.ps1'
[IO.File]::WriteAllText($RuleFile, $RuleText, [Text.Encoding]::ASCII)
[IO.File]::WriteAllText($UnruleFile, $UnruleText, [Text.Encoding]::ASCII)
# The rule as the elevated run's third argument, and as printed for the
# person to paste.
$RuleArg = " {`n" + $RuleText.TrimEnd("`n") + "`n}"
$RuleBlock = "Run this once in PowerShell opened as Administrator:`n`n" + $RuleText.TrimEnd("`n") + "`n"
$UnruleBlock = "Run this once in PowerShell opened as Administrator:`n`n" + $UnruleText.TrimEnd("`n") + "`n"

# The block every test installer carries instead of the system calls.
$TestBlock = @'
    # >>> system calls (TEST COPY: scripts/install-test.ps1)
    function Write-TestCall([string]$Line) {
        [IO.File]::AppendAllText((Join-Path -Path $env:NWT_STATE -ChildPath 'calls'), "$Line`n")
    }
    function Get-OsArch {
        [IO.File]::ReadAllText((Join-Path -Path $env:NWT_STATE -ChildPath 'arch')).Trim()
    }
    function Test-Elevated {
        Test-Path -LiteralPath (Join-Path -Path $env:NWT_STATE -ChildPath 'elevated')
    }
    function Get-UserSid {
        $f = Join-Path -Path $env:NWT_STATE -ChildPath 'sid'
        if (Test-Path -LiteralPath $f) {
            return [IO.File]::ReadAllText($f)
        }
        [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    }
    function Read-UserPath {
        $f = Join-Path -Path $env:NWT_STATE -ChildPath 'userpath.json'
        if (-not (Test-Path -LiteralPath $f)) {
            return $null
        }
        [IO.File]::ReadAllText($f) | ConvertFrom-Json
    }
    function Write-UserPath([string]$Value, [string]$Kind) {
        Write-TestCall "Write-UserPath [$Kind] [$Value]"
        $j = [pscustomobject]@{ Value = $Value; Kind = $Kind } | ConvertTo-Json -Compress
        [IO.File]::WriteAllText((Join-Path -Path $env:NWT_STATE -ChildPath 'userpath.json'), $j)
    }
    function Invoke-ElevatedPowerShell([string]$FilePath, [string[]]$ArgumentList) {
        Write-TestCall "Invoke-ElevatedPowerShell [$FilePath]"
        [IO.File]::WriteAllLines((Join-Path -Path $env:NWT_STATE -ChildPath 'uac-args'), [string[]](@($FilePath) + $ArgumentList))
        $f = Join-Path -Path $env:NWT_STATE -ChildPath 'uac-result'
        if (Test-Path -LiteralPath $f) {
            return [int][IO.File]::ReadAllText($f)
        }
        0
    }
    function Test-CanAsk {
        Test-Path -LiteralPath (Join-Path -Path $env:NWT_STATE -ChildPath 'can-ask')
    }
    function Read-Answer([string]$Prompt) {
        Write-TestCall "Read-Answer [$Prompt]"
        $f = Join-Path -Path $env:NWT_STATE -ChildPath 'answer'
        if (Test-Path -LiteralPath $f) {
            return [IO.File]::ReadAllText($f)
        }
        $null
    }
    function Get-MeshRuleState {
        Write-TestCall 'Get-MeshRuleState'
        $f = Join-Path -Path $env:NWT_STATE -ChildPath 'mesh-rule'
        if (Test-Path -LiteralPath $f) {
            return [IO.File]::ReadAllText($f).Trim()
        }
        'missing'
    }
    # Open at login's value: the case's own key, never the Run key.
    function Get-RunKey {
        $k = [string]$env:NWT_RUNKEY
        if ($k -cnotmatch '\AHKCU:\\Software\\NestworkTest-[0-9a-f]{32}\z') {
            throw "test: NWT_RUNKEY is not a test key: [$k]"
        }
        $k
    }
    function Start-NestworkApp([string]$AppExe) {
        Write-TestCall "Start-NestworkApp [$AppExe]"
        if (Test-Path -LiteralPath (Join-Path -Path $env:NWT_STATE -ChildPath 'start-fails')) {
            throw 'test: the app did not start'
        }
        if (Test-Path -LiteralPath (Join-Path -Path $env:NWT_STATE -ChildPath 'no-desktop')) {
            return 'no-desktop'
        }
        $f = Join-Path -Path $env:NWT_STATE -ChildPath 'app-exit'
        if (Test-Path -LiteralPath $f) {
            return 'exited ' + [IO.File]::ReadAllText($f).Trim()
        }
        'running'
    }
    # <<< system calls
'@

# Shadows defined in every case before the script under test runs.
$Prelude = @'
Set-StrictMode -Version Latest
function global:Write-TestCall([string]$Line) {
    [IO.File]::AppendAllText((Join-Path -Path $env:NWT_STATE -ChildPath 'calls'), "$Line`n")
}
function global:Test-State([string]$Name) {
    Test-Path -LiteralPath (Join-Path -Path $env:NWT_STATE -ChildPath $Name)
}
function global:Read-State([string]$Name) {
    [IO.File]::ReadAllText((Join-Path -Path $env:NWT_STATE -ChildPath $Name)).Trim()
}
function global:Invoke-WebRequest {
    [CmdletBinding()]
    param([string]$Uri, [string]$OutFile, [switch]$UseBasicParsing, [int]$TimeoutSec)
    Write-TestCall "Invoke-WebRequest [$Uri] [$OutFile] [$($UseBasicParsing.IsPresent)] [$TimeoutSec]"
    if (-not $UseBasicParsing -or -not $OutFile) { throw 'test: Invoke-WebRequest without -UseBasicParsing -OutFile' }
    if ($Uri.StartsWith('file:///')) {
        Copy-Item -LiteralPath ([Uri]$Uri).LocalPath -Destination $OutFile
        return
    }
    throw "test: no network ($Uri)"
}
function global:Start-Process {
    [CmdletBinding()]
    param([string]$FilePath, [string[]]$ArgumentList, [switch]$NoNewWindow, [switch]$PassThru, [switch]$Wait, [string]$Verb)
    Write-TestCall ("Start-Process [$FilePath] " + (($ArgumentList | ForEach-Object { "[$_]" }) -join ' ') + " NoNewWindow=$($NoNewWindow.IsPresent) PassThru=$($PassThru.IsPresent) Verb=$Verb")
    if ($Verb) { throw 'test: no elevation in tests' }
    $leaf = Split-Path -Leaf $FilePath
    $rc = 0
    if (Test-State "rc-$leaf") { $rc = [int](Read-State "rc-$leaf") }
    if ($leaf -eq 'msiexec.exe') {
        $log = $ArgumentList[[array]::IndexOf($ArgumentList, '/l*v') + 1].Trim('"')
        [IO.File]::WriteAllText($log, "fake msiexec log`n")
        if (Test-State 'hang-msiexec.exe') {
            # As a running msiexec does: the package stays open.
            $global:NwtHeld = [IO.File]::Open($ArgumentList[1].Trim('"'), 'Open', 'Read', 'Read')
        }
        if (Test-State 'msi-creates') {
            $ray = Read-State 'msi-creates'
            $null = New-Item -ItemType Directory -Path (Split-Path -Parent $ray) -Force
            [IO.File]::WriteAllText($ray, 'fake ray')
        }
    }
    # sc.exe start: the service runs, unless it is stuck in "start pending".
    if ($leaf -eq 'sc.exe' -and $ArgumentList[0] -eq 'start' -and (Test-State 'service') -and -not (Test-State 'service-stuck') -and -not (Test-State 'hang-sc.exe')) {
        [IO.File]::WriteAllText((Join-Path -Path $env:NWT_STATE -ChildPath 'service'), 'Running')
    }
    $o = [pscustomobject]@{ Handle = [IntPtr]::Zero; ExitCode = $rc; Hang = (Test-State "hang-$leaf") }
    $o | Add-Member -MemberType ScriptMethod -Name WaitForExit -Value { param($ms) -not $this.Hang }
    $o
}
function global:Stop-Process {
    [CmdletBinding()]
    param([int[]]$Id, [switch]$Force)
    Write-TestCall "Stop-Process [$($Id -join ',')]"
    if (Test-State 'stop-fails') { throw 'Access is denied' }
    $mine = @()
    if (Test-State 'stoppable') { $mine = @((Read-State 'stoppable') -split '\s+') }
    foreach ($i in $Id) {
        if ($mine -notcontains [string]$i) { throw "test: pid $i was not started by the test" }
        Microsoft.PowerShell.Management\Stop-Process -Id $i -Force
    }
}
function global:Get-Service {
    [CmdletBinding()]
    param([string]$Name)
    Write-TestCall "Get-Service [$Name]"
    if (Test-State 'service') { [pscustomobject]@{ Name = $Name; Status = (Read-State 'service') } }
}
function global:Start-Service {
    [CmdletBinding()]
    param([string]$Name)
    Write-TestCall "Start-Service [$Name]"
    [IO.File]::WriteAllText((Join-Path -Path $env:NWT_STATE -ChildPath 'service'), 'Running')
}
function global:Get-Acl {
    [CmdletBinding()]
    param([string]$LiteralPath)
    Write-TestCall "Get-Acl [$LiteralPath]"
    $owner = 'S-1-5-32-544'
    if (Test-State 'acl-owner') { $owner = Read-State 'acl-owner' }
    $o = [pscustomobject]@{ Owner = $owner }
    $o | Add-Member -MemberType ScriptMethod -Name GetOwner -Value { param($t) [pscustomobject]@{ Value = $this.Owner } }
    $o
}
function global:Set-Acl {
    [CmdletBinding()]
    param([string]$LiteralPath, $AclObject)
    Write-TestCall "Set-Acl [$LiteralPath] [$($AclObject.GetSecurityDescriptorSddlForm('Owner, Access'))]"
}
function global:Start-Sleep {
    [CmdletBinding()]
    param([int]$Seconds)
    Write-TestCall "Start-Sleep [$Seconds]"
}
# Windows Firewall's persistent store: one rule per line (JSON) in the file
# fw. As strict as the NetSecurity cmdlets for what L5's scripts use: only
# -PolicyStore PersistentStore; -Name that finds nothing is an error (which
# -ErrorAction SilentlyContinue hides); a second rule of one name is refused.
function global:Read-FwRule {
    $f = Join-Path -Path $env:NWT_STATE -ChildPath 'fw'
    if (Test-Path -LiteralPath $f) {
        foreach ($l in [IO.File]::ReadAllLines($f)) {
            if ($l) { $l | ConvertFrom-Json }
        }
    }
}
function global:Write-FwRule($Rules) {
    $lines = @($Rules | Where-Object { $null -ne $_ } | ForEach-Object { $_ | ConvertTo-Json -Compress })
    [IO.File]::WriteAllLines((Join-Path -Path $env:NWT_STATE -ChildPath 'fw'), [string[]]$lines)
}
function global:Get-NetFirewallRule {
    [CmdletBinding()]
    param([string]$Name, [string]$PolicyStore)
    Write-TestCall "Get-NetFirewallRule [$Name] [$PolicyStore]"
    if ($PolicyStore -cne 'PersistentStore') { throw 'test: Get-NetFirewallRule without -PolicyStore PersistentStore' }
    # A standard account that may not read the store (the CIM error id).
    if (Test-State 'fw-denied') {
        Write-Error -Message 'Access is denied.' -ErrorId 'Windows System Error 5' -Category PermissionDenied
        return
    }
    $all = @(Read-FwRule)
    if (-not $Name) { return $all }
    $hit = @($all | Where-Object { $_.Name -eq $Name })
    if ($hit.Count -eq 0) {
        # The real error id: CmdletizationQuery_NotFound_Name,Get-NetFirewallRule.
        Write-Error -Message "No MSFT_NetFirewallRule objects found with property 'Name' equal to '$Name'.  Verify the value of the property and retry." -ErrorId 'CmdletizationQuery_NotFound_Name' -Category ObjectNotFound
        return
    }
    $hit
}
function global:New-NetFirewallRule {
    [CmdletBinding()]
    param([string]$Name, [string]$DisplayName, [string]$Group, [string]$PolicyStore, [string]$Direction, [string]$Action, [string]$Enabled, [Alias('Profile')][string]$RuleProfile, [string]$Protocol, [string[]]$LocalAddress, [string[]]$RemoteAddress, [string]$EdgeTraversalPolicy)
    Write-TestCall "New-NetFirewallRule [$Name] [$Group] [$PolicyStore]"
    if ($PolicyStore -cne 'PersistentStore') { throw 'test: New-NetFirewallRule without -PolicyStore PersistentStore' }
    $all = @(Read-FwRule)
    if (@($all | Where-Object { $_.Name -eq $Name }).Count -gt 0) { throw 'Cannot create a file when that file already exists.' }
    $r = [pscustomobject]@{ Name = $Name; DisplayName = $DisplayName; Group = $Group; Enabled = $Enabled; Direction = $Direction; Action = $Action; Profile = $RuleProfile; Protocol = $Protocol; LocalAddress = ($LocalAddress -join ','); RemoteAddress = ($RemoteAddress -join ','); EdgeTraversalPolicy = $EdgeTraversalPolicy }
    Write-FwRule (@($all) + $r)
    $r
}
function global:Set-NetFirewallRule {
    [CmdletBinding()]
    param([Parameter(ValueFromPipeline = $true)]$InputObject, [string]$Direction, [string]$Action, [string]$Enabled, [Alias('Profile')][string]$RuleProfile, [string]$Protocol, [string[]]$LocalAddress, [string[]]$RemoteAddress, [string]$EdgeTraversalPolicy)
    process {
        Write-TestCall "Set-NetFirewallRule [$($InputObject.Name)]"
        $all = @(Read-FwRule)
        foreach ($r in $all) {
            if ($r.Name -eq $InputObject.Name) {
                foreach ($k in @($PSBoundParameters.Keys | Where-Object { $_ -ne 'InputObject' })) {
                    $v = $PSBoundParameters[$k] -join ','
                    if ($k -eq 'RuleProfile') { $k = 'Profile' }
                    $r.$k = $v
                }
            }
        }
        Write-FwRule $all
    }
}
function global:Remove-NetFirewallRule {
    [CmdletBinding()]
    param([Parameter(ValueFromPipeline = $true)]$InputObject)
    process {
        Write-TestCall "Remove-NetFirewallRule [$($InputObject.Name)]"
        Write-FwRule @(@(Read-FwRule) | Where-Object { $_.Name -ne $InputObject.Name })
    }
}
'@

# render <out> <version> [base folder]: a test installer.
function New-Installer([string]$Out, [string]$Version, [string]$Base) {
    if (-not $Base) {
        $Base = $Srv
    }
    $raw = "$Out.rendered"
    $null = Invoke-Repo 'release-steps.sh' @('render-install-ps1-test', ('file:///' + (Get-Unix $Base) + '/'), (Get-Unix $Template), (Get-Unix $raw), $Version, "v$RayVer", (Get-Unix (Join-Path -Path $Srv -ChildPath "v$Version")), (Get-Unix $Pins), (Get-Unix $Elevated), (Get-Unix $RuleFile), (Get-Unix $UnruleFile))
    $text = [IO.File]::ReadAllText($raw)
    $start = $text.IndexOf('    # >>> system calls')
    $endMark = '    # <<< system calls'
    $end = $text.IndexOf($endMark)
    Assert ($start -gt 0 -and $end -gt $start) 'system-calls block in the rendered installer'
    $text = $text.Substring(0, $start) + $TestBlock.Replace("`r`n", "`n") + $text.Substring($end + $endMark.Length)
    [IO.File]::WriteAllText($Out, $text, [Text.Encoding]::ASCII)
}

# --- Cases --------------------------------------------------------------------
$script:CaseN = 0
# New-Case <name>: sets $C (folder), $Local, $UserProfileDir, $TempDir,
# $ProgFiles, $State, $Inst (installer for $V), $InstallDir, $Exe, $AppDataDir,
# $AppExe, $Lnk (the Start-menu shortcut) and $RunKey (Open at login's test key).
function New-Case([string]$Name, [string]$Arch) {
    $script:CaseN++
    $script:C = Join-Path -Path $Tmp -ChildPath ("c$($script:CaseN) $Name")
    $script:Local = Join-Path -Path $C -ChildPath 'local app data'
    $script:UserProfileDir = Join-Path -Path $C -ChildPath 'user profile'
    $script:TempDir = Join-Path -Path $C -ChildPath 'temp dir'
    $script:ProgFiles = Join-Path -Path $C -ChildPath 'Program Files'
    $script:State = Join-Path -Path $C -ChildPath 'state'
    $script:AppDataDir = Join-Path -Path $C -ChildPath 'roaming app data'
    foreach ($d in @($Local, $UserProfileDir, $TempDir, $ProgFiles, $State, $AppDataDir)) {
        $null = New-Item -ItemType Directory -Path $d -Force
    }
    if (-not $Arch) {
        $Arch = 'X64'
    }
    [IO.File]::WriteAllText((Join-Path -Path $State -ChildPath 'arch'), $Arch)
    [IO.File]::WriteAllText((Join-Path -Path $State -ChildPath 'calls'), '')
    $script:Inst = Join-Path -Path $Tmp -ChildPath "install-$V.ps1"
    $script:InstallDir = Join-Path -Path $Local -ChildPath 'Programs\Nestwork'
    $script:Exe = Join-Path -Path $InstallDir -ChildPath 'nestwork.exe'
    $script:AppExe = Join-Path -Path $InstallDir -ChildPath 'nestwork-app.exe'
    $script:Lnk = Join-Path -Path $AppDataDir -ChildPath 'Microsoft\Windows\Start Menu\Programs\Nestwork.lnk'
    $script:RunKey = 'HKCU:\Software\NestworkTest-' + [Guid]::NewGuid().ToString('N')
    $script:RunKeys += $RunKey
}
function Set-State([string]$Name, [string]$Value) {
    [IO.File]::WriteAllText((Join-Path -Path $State -ChildPath $Name), $Value)
}
function Get-CallLog {
    [IO.File]::ReadAllText((Join-Path -Path $State -ChildPath 'calls'))
}
function Clear-CallLog {
    [IO.File]::WriteAllText((Join-Path -Path $State -ChildPath 'calls'), '')
}
function Get-CaseEnv([hashtable]$Extra) {
    $e = @{ LOCALAPPDATA = $Local; APPDATA = $AppDataDir; USERPROFILE = $UserProfileDir; TEMP = $TempDir; TMP = $TempDir; ProgramW6432 = $ProgFiles; NWT_STATE = $State; NWT_RUNKEY = $RunKey }
    if ($null -ne $Extra) {
        foreach ($k in $Extra.Keys) {
            $e[$k] = $Extra[$k]
        }
    }
    $e
}
# Run-Text <script text after the prelude> [args] [env]: sets $Out and $Rc.
function Invoke-CaseText([string]$Body, [string[]]$Arguments, [hashtable]$Extra) {
    $file = Join-Path -Path $C -ChildPath 'case.ps1'
    Write-Text $file ($Prelude + "`n" + $Body + "`n")
    $r = Invoke-Child -File $Shell -Arguments (@('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $file) + $Arguments) -Env (Get-CaseEnv $Extra) -Seconds 180
    $script:Out = $r.Out
    $script:Rc = $r.Code
}
# Runs an installer the way a saved copy runs (-File semantics).
function Invoke-Installer([string]$Installer, [string[]]$Arguments, [hashtable]$Extra) {
    if (-not $Installer) {
        $Installer = $Inst
    }
    Invoke-CaseText "& '$Installer' @args`nexit `$LASTEXITCODE" $Arguments $Extra
}
function Assert-Rc([int]$Want, [string]$Name) {
    Assert ($script:Rc -eq $Want) "${Name}: exit $($script:Rc), want $Want; output: $($script:Out)"
}
function Assert-Out([string]$Pattern, [string]$Name) {
    Assert ($script:Out -match $Pattern) "${Name}: output does not match /$Pattern/: $($script:Out)"
}
function Get-Called([string]$Text) {
    (Get-CallLog).Contains($Text)
}
# Names, sizes and hashes of everything an installer may change.
function Get-Snapshot {
    $lines = foreach ($d in @($Local, $AppDataDir, $UserProfileDir, $TempDir, $ProgFiles)) {
        foreach ($i in @(Get-ChildItem -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue)) {
            if ($i.PSIsContainer) {
                "d $($i.FullName)"
            } else {
                "f $($i.FullName) $(Get-Sha256 $i.FullName)"
            }
        }
    }
    # What PowerShell itself makes (module analysis cache, startup profile
    # data, profile folders), not the installer.
    $own = @((Join-Path -Path $Local -ChildPath 'Microsoft'), (Join-Path -Path $AppDataDir -ChildPath 'Microsoft\Windows\PowerShell'), (Join-Path -Path $UserProfileDir -ChildPath 'AppData'), (Join-Path -Path $UserProfileDir -ChildPath 'Documents'))
    $kept = foreach ($l in @($lines)) {
        $p = ($l.Substring(2) -split ' ')[0]
        $mine = $true
        foreach ($o in $own) {
            if ($l.Substring(2).StartsWith($o, [StringComparison]::OrdinalIgnoreCase)) {
                $mine = $false
            }
        }
        if ($mine -and $p) {
            $l
        }
    }
    (@($kept) | Sort-Object) -join "`n"
}
function Assert-Unchanged([string]$Before, [string]$Name) {
    $now = Get-Snapshot
    if ($now -cne $Before) {
        $b = @($Before -split "`n")
        $n = @($now -split "`n")
        $d = @($b | Where-Object { $_ -and $n -cnotcontains $_ } | ForEach-Object { "- $_" }) + @($n | Where-Object { $_ -and $b -cnotcontains $_ } | ForEach-Object { "+ $_" })
        Fail "${Name}: files changed:`n$($d -join "`n")"
    }
}
function Get-InstalledVersion {
    if (-not (Test-Path -LiteralPath $Exe)) {
        return ''
    }
    (Invoke-Child -File $Exe -Arguments @('--version') -Env @{} -Seconds 30).Out.Trim()
}
function Get-UserPathValue {
    $f = Join-Path -Path $State -ChildPath 'userpath.json'
    if (-not (Test-Path -LiteralPath $f)) {
        return $null
    }
    [IO.File]::ReadAllText($f) | ConvertFrom-Json
}
# A process started from the install folder: `daemon` (an engine) or
# `shell` (another Nestwork program).
function Start-Engine([string]$Word) {
    if (-not $Word) {
        $Word = 'daemon'
    }
    Start-Program $Exe $Word
}
# Path [Word]: a process the shadowed Stop-Process may stop (by pid).
function Start-Program([string]$Path, [string]$Word) {
    if ($Word) {
        $p = Start-Process -FilePath $Path -ArgumentList $Word -PassThru -WindowStyle Hidden
    } else {
        $p = Start-Process -FilePath $Path -PassThru -WindowStyle Hidden
    }
    $script:Started += $p.Id
    $mine = ''
    if (Test-Path -LiteralPath (Join-Path -Path $State -ChildPath 'stoppable')) {
        $mine = [IO.File]::ReadAllText((Join-Path -Path $State -ChildPath 'stoppable')) + ' '
    }
    Set-State 'stoppable' ($mine + [string]$p.Id)
    $p.Id
}
# Open at login's value in the case's test key: $null when there is none.
function Get-RunData {
    if (-not (Test-Path -LiteralPath $RunKey)) {
        return $null
    }
    $k = Get-Item -LiteralPath $RunKey
    if (@($k.GetValueNames()) -notcontains 'Nestwork') {
        return $null
    }
    [string]$k.GetValue('Nestwork', $null, 'DoNotExpandEnvironmentNames')
}
function Get-RunKind {
    [string](Get-Item -LiteralPath $RunKey).GetValueKind('Nestwork')
}
function Set-RunData([string]$Data, [string]$Kind) {
    if (-not (Test-Path -LiteralPath $RunKey)) {
        $null = New-Item -Path $RunKey
    }
    $null = New-ItemProperty -LiteralPath $RunKey -Name 'Nestwork' -Value $Data -PropertyType $Kind -Force
}
function Remove-RunData {
    Remove-ItemProperty -LiteralPath $RunKey -Name 'Nestwork'
}
# The shortcut at Path: its target and working folder.
function Get-Lnk([string]$Path) {
    if (-not $Path) {
        $Path = $Lnk
    }
    $l = (New-Object -ComObject WScript.Shell).CreateShortcut($Path)
    [pscustomobject]@{ Target = [string]$l.TargetPath; Dir = [string]$l.WorkingDirectory }
}
# A shortcut at Path that starts Target.
function New-Lnk([string]$Path, [string]$Target) {
    $null = New-Item -ItemType Directory -Path (Split-Path -Parent $Path) -Force
    $l = (New-Object -ComObject WScript.Shell).CreateShortcut($Path)
    $l.TargetPath = $Target
    $l.Save()
}
function Get-AppVersionText {
    if (-not (Test-Path -LiteralPath $AppExe)) {
        return ''
    }
    (Invoke-Child -File $AppExe -Arguments @('--version') -Env @{} -Seconds 30).Out.Trim()
}
function Test-Alive([int]$Id) {
    $null -ne (Get-Process -Id $Id -ErrorAction SilentlyContinue)
}
# The elevated script as install.ps1 launches it: install.ps1's own
# Get-CompactScript, taken from the release render (below).
function Get-CompactText([string]$Text) {
    Get-CompactScript $Text
}
# The parser tokens of a script as "Kind Text", without comments and line
# continuations; a run of line ends counts as one, and none at the start or
# the end (so a dropped comment or blank line changes nothing, but a line
# continuation that now joins two statements does). $null when it does not
# parse.
function Get-CodeToken([string]$Text) {
    $tokens = $null
    $errors = $null
    $null = [Management.Automation.Language.Parser]::ParseInput($Text, [ref]$tokens, [ref]$errors)
    if (@($errors).Count -gt 0) {
        return $null
    }
    $list = New-Object -TypeName System.Collections.Generic.List[string]
    foreach ($t in $tokens) {
        $kind = [string]$t.Kind
        if ($kind -ceq 'Comment' -or $kind -ceq 'LineContinuation') {
            continue
        }
        if ($kind -ceq 'NewLine') {
            if ($list.Count -eq 0 -or $list[$list.Count - 1] -ceq 'NewLine') {
                continue
            }
            $list.Add('NewLine')
            continue
        }
        if ($kind -ceq 'EndOfInput' -and $list.Count -gt 0 -and $list[$list.Count - 1] -ceq 'NewLine') {
            $list.RemoveAt($list.Count - 1)
        }
        $list.Add("$kind $($t.Text)")
    }
    , $list.ToArray()
}
# True when compacting Text keeps every code token, in order.
function Test-CompactKeepsCode([string]$Text) {
    $a = Get-CodeToken $Text
    $b = Get-CodeToken (Get-CompactScript $Text)
    if ($null -eq $a -or $null -eq $b -or $a.Count -ne $b.Count) {
        return $false
    }
    for ($i = 0; $i -lt $a.Count; $i++) {
        if ($a[$i] -cne $b[$i]) {
            return $false
        }
    }
    $true
}
function Get-Decoded([string]$Base64) {
    [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Base64))
}
# The last case's output with LF line ends.
function Get-OutText {
    $script:Out.Replace("`r`n", "`n")
}

try {
    Write-Output "# install.ps1 under $Shell ($($PSVersionTable.PSEdition) $($PSVersionTable.PSVersion))"
    foreach ($ver in @($Old, $V, $New)) {
        New-Installer (Join-Path -Path $Tmp -ChildPath "install-$ver.ps1") $ver
    }
    New-Installer (Join-Path -Path $Tmp -ChildPath 'install-bad.ps1') $V $Bad

    # -- Render --------------------------------------------------------------
    $prodDir = Join-Path -Path $Root -ChildPath 'target\install-ps1'
    $null = New-Item -ItemType Directory -Path $prodDir -Force
    $prod = Join-Path -Path $prodDir -ChildPath 'install.ps1'
    $null = Invoke-Repo 'release-steps.sh' @('render-install-ps1', (Get-Unix $Template), (Get-Unix $prod), $V, "v$RayVer", (Get-Unix (Join-Path -Path $Srv -ChildPath "v$V")), (Get-Unix $Pins), (Get-Unix $Elevated), (Get-Unix $RuleFile), (Get-Unix $UnruleFile))
    $prodText = [IO.File]::ReadAllText($prod)
    $tplText = [IO.File]::ReadAllText($Template)
    $block = { param($t) $t.Substring($t.IndexOf('    # >>> system calls'), $t.IndexOf('    # <<< system calls') - $t.IndexOf('    # >>> system calls')) }
    Assert ((& $block $prodText) -ceq (& $block $tplText)) 'release install.ps1: system-calls block differs from the template'
    Assert (-not ($prodText -match 'NWT_|file:|TEST COPY')) 'release install.ps1 has a test seam'
    Assert ($prodText.Contains("    `$BaseUrl = 'https://github.com/amjadbouhouch/nestwork/releases/download/'")) 'release base URL'
    Assert ($prodText.Contains("    `$ArchiveSha256 = '$(Get-Sha256 (Join-Path -Path $Srv -ChildPath "v$V\nestwork-v$V-windows-x86_64.zip"))'")) 'archive hash baked in'
    Assert ($prodText.Contains("    `$ElevatedScript = @'`n" + $ElevatedText + "'@`n")) 'elevated script not carried unchanged'
    Assert ($prodText.Contains("    `$RuleScript = @'`n" + $RuleText + "'@`n")) 'firewall rule script not carried unchanged'
    Assert ($prodText.Contains("    `$RuleRemove = @'`n" + $UnruleText + "'@`n")) 'firewall rule removal not carried unchanged'
    foreach ($f in @($prod, (Join-Path -Path $Tmp -ChildPath "install-$V.ps1"))) {
        $tokens = $null
        $errors = $null
        $null = [Management.Automation.Language.Parser]::ParseFile($f, [ref]$tokens, [ref]$errors)
        Assert (@($errors).Count -eq 0) "$f does not parse: $($errors | Out-String)"
    }
    Pass 'render_release_install_ps1_has_no_test_seam'
    Pass 'render_carries_the_elevated_script_unchanged'
    Pass 'render_carries_the_firewall_rule_scripts_unchanged'

    # The one compactor is the release file's Get-CompactScript; the elevated
    # script keeps every parser token through it (a multi-line string or a
    # line continuation it would change fails here; so do the two samples).
    $ast = [Management.Automation.Language.Parser]::ParseInput($prodText, [ref]$null, [ref]$null)
    $fn = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -ceq 'Get-CompactScript' }, $true))
    Assert ($fn.Count -eq 1) 'Get-CompactScript in the release install.ps1'
    . ([scriptblock]::Create($fn[0].Extent.Text))
    Assert (-not ($ElevatedText -cmatch '[^\t\n\x20-\x7e]')) 'the elevated script is not ASCII (tab, LF, printable)'
    Assert (Test-CompactKeepsCode $ElevatedText) 'compacting the elevated script changes its code tokens'
    Assert (-not (Test-CompactKeepsCode "`$x = 'a`n  # b'`nWrite-Output `$x`n")) 'the token check missed a multi-line string'
    Assert (-not (Test-CompactKeepsCode "Write-Output a ```n`n  b`n")) 'the token check missed a line continuation'
    Assert (-not (Test-CompactKeepsCode "`$x = `"a`n    b`"`n")) 'the token check missed indentation inside a string'
    # The longest SID the script takes still fits the command line.
    $longSid = 'S-1-5-21-4294967295-4294967295-4294967295-4294967295'
    $longCmd = "& {`n" + (Get-CompactScript $ElevatedText) + "`n} '$longSid' 'install'" + $RuleArg
    $longLine = "`"$($WinPs.Replace('System32', 'Sysnative'))`" -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand " + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($longCmd))
    Assert ($longLine.Length -lt 28000) "UAC command line $($longLine.Length) characters (limit 32767; keep room)"
    Pass 'compact_script_keeps_every_code_token'

    # The installer and the elevated script agree: the same SID pattern, a
    # sentence for every exit code, an outer wait longer than the inner
    # limits, and the minutes the messages name.
    $tplSid = ([regex]::Match($tplText, "(?m)^    \`$SidPattern = '(.*)'$")).Groups[1].Value
    $elevSid = ([regex]::Match($ElevatedText, "(?m)^\`$SidPattern = '(.*)'$")).Groups[1].Value
    Assert ($tplSid -ne '' -and $tplSid -ceq $elevSid) "SID patterns differ: [$tplSid] [$elevSid]"
    $codes = @([regex]::Matches($ElevatedText, 'Exit-Setup ([0-9]+) ') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    Assert ($codes.Count -ge 12) "exit codes found: $($codes -join ' ')"
    foreach ($c in $codes) {
        Assert ($tplText -match "(?m)^            $c \{ return ") "exit $c of the elevated script has no Get-RayfishFailure sentence"
        Assert ($ElevatedText -match "(?m)^#.*\b$c [A-Za-z]") "exit $c is not in the elevated script's header list"
    }
    $limit = { param($n) [int]([regex]::Match($ElevatedText, "(?m)^\`$$n = ([0-9]+)$")).Groups[1].Value }
    $inner = 0
    foreach ($m in [regex]::Matches($ElevatedText, "(?m)^\`$[A-Za-z]+Seconds = ([0-9]+)$")) {
        $inner += [int]$m.Groups[1].Value
    }
    Assert ((& $limit 'StartSeconds') -gt 0) 'StartSeconds limit'
    $outer = [int]([regex]::Match($tplText, "(?m)^    \`$ElevatedWaitSeconds = ([0-9]+)$")).Groups[1].Value
    Assert ($inner -gt 0 -and $outer -ge $inner + 300) "elevated limits sum to $inner s; install.ps1 waits $outer s (needs 5 minutes more)"
    Assert ($tplText.Contains("took more than $((& $limit 'DownloadSeconds') / 60) minutes")) 'download minutes in the 12 sentence'
    Assert ($tplText.Contains("still running after $((& $limit 'MsiSeconds') / 60) minutes")) 'msiexec minutes in the 19 sentence'
    Pass 'installer_and_elevated_script_agree'

    # -- Install -----------------------------------------------------------------
    New-Case 'fresh'
    Invoke-Installer
    Assert-Rc 0 'fresh install'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'nestwork.exe not installed'
    foreach ($f in @('LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-LICENSES.html')) {
        Assert (Test-Path -LiteralPath (Join-Path -Path $InstallDir -ChildPath $f)) "$f not installed"
    }
    Assert (Get-Called "Invoke-WebRequest [file:///$(Get-Unix $Srv)/v$V/nestwork-v$V-windows-x86_64.zip]") "download: $(Get-CallLog)"
    Assert (Get-Called '] [True] [300]') 'download without -UseBasicParsing or a timeout'
    Assert (@(Get-ChildItem -LiteralPath $TempDir -Force).Count -eq 0) 'temp folder left behind'
    $up = Get-UserPathValue
    Assert ($null -ne $up -and $up.Value -ceq $InstallDir -and $up.Kind -ceq 'ExpandString') "user PATH: $($up | ConvertTo-Json -Compress)"
    Assert-Out 'added .* to your user PATH' 'PATH message'
    Assert-Out "Nestwork $V is installed" 'final message'
    Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) 'UAC launched without -WithRayfish'
    Assert (-not (Get-Called 'Stop-Process')) 'stopped something on a fresh install'
    # Without -WithRayfish: L5's rule, printed (read-only check first).
    Assert ((Get-Called 'Get-MeshRuleState') -and (Get-OutText).Contains($RuleBlock)) "rule block not printed on a plain install: $($script:Out)"
    Assert (-not (Get-Called 'NetFirewallRule')) 'a firewall cmdlet ran on a plain install'
    # The tray app: next to nestwork.exe, a Start-menu shortcut, Open at
    # login as the app writes it, and started last.
    Assert ((Get-AppVersionText) -ceq "Nestwork $V") 'nestwork-app.exe not installed'
    $l = Get-Lnk
    Assert ((Test-Path -LiteralPath $Lnk) -and $l.Target -eq $AppExe -and $l.Dir -eq $InstallDir) "shortcut: $($l | ConvertTo-Json -Compress)"
    Assert ((Get-RunData) -ceq "`"$AppExe`" --autostart" -and (Get-RunKind) -ceq 'String') "Run value: [$(Get-RunData)]"
    Assert-Out 'added Nestwork to your Start menu' 'shortcut message'
    Assert-Out 'turned on Open at login \(value Nestwork in your Run key' 'Open at login message'
    Assert (Get-Called "Start-NestworkApp [$AppExe]") "app not started: $(Get-CallLog)"
    Assert-Out 'started the Nestwork app' 'start message'
    Assert ((Get-OutText).IndexOf('started the Nestwork app') -gt (Get-OutText).IndexOf('Run this once in PowerShell')) 'the app was not started last'
    Pass 'fresh_install_per_user'
    Pass 'fresh_install_adds_the_app_shortcut_and_open_at_login'
    Pass 'paths_with_spaces'
    Pass 'plain_install_prints_the_rule_block'

    Clear-CallLog
    Set-State 'mesh-rule' 'present'
    $before = Get-Snapshot
    Invoke-Installer
    Assert-Rc 0 'same version'
    Assert (-not (Get-OutText).Contains($RuleText.TrimEnd("`n"))) 'rule block printed although the rule is there'
    Assert-Out "Nestwork $V is already installed" 'same version'
    Assert-Unchanged $before 'same version changed files'
    Assert (-not (Get-Called 'Invoke-WebRequest') -and -not (Get-Called 'Write-UserPath')) "same version downloaded or wrote PATH: $(Get-CallLog)"
    Assert ((Get-RunData) -ceq "`"$AppExe`" --autostart") 'same version changed the Run value'
    Assert (-not ($script:Out -match 'Open at login|Start menu')) "same version touched the shortcut or Open at login: $($script:Out)"
    Assert (Get-Called "Start-NestworkApp [$AppExe]") 'same version: app not started'
    Pass 'same_version_already_installed_exit_0'
    # Could not check the rule: the block, with "if it is there".
    Set-State 'mesh-rule' 'unknown'
    Invoke-Installer
    Assert-Rc 0 'rule unknown'
    Assert-Out 'could not check whether that rule is already there; if it is, running this changes nothing' 'unknown rule wording'
    Assert ((Get-OutText).Contains($RuleBlock)) "rule block not printed when the check could not tell: $($script:Out)"
    Pass 'plain_install_unknown_rule_prints_the_block'

    New-Case 'path-kept'
    Set-State 'userpath.json' '{"Value":"C:\\Tools;%USERPROFILE%\\bin;","Kind":"ExpandString"}'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    Assert-Rc 0 'install old'
    Invoke-Installer
    Assert-Rc 0 'upgrade'
    $up = Get-UserPathValue
    Assert ($up.Value -ceq "C:\Tools;%USERPROFILE%\bin;$InstallDir" -and $up.Kind -ceq 'ExpandString') "PATH after two installs: $($up.Value) ($($up.Kind))"
    Assert (([regex]::Matches((Get-CallLog), 'Write-UserPath')).Count -eq 1) "PATH written more than once: $(Get-CallLog)"
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall'
    Assert ((Get-UserPathValue).Value -ceq 'C:\Tools;%USERPROFILE%\bin') "PATH after uninstall: $((Get-UserPathValue).Value)"
    New-Case 'path-present'
    Set-State 'userpath.json' ('{"Value":"' + ($InstallDir.ToUpperInvariant() + '\').Replace('\', '\\') + '","Kind":"String"}')
    Invoke-Installer
    Assert-Rc 0 'PATH already has the folder'
    Assert (-not (Get-Called 'Write-UserPath')) 'PATH entry added twice'
    Pass 'user_path_entry_added_once_and_removed_on_uninstall'

    New-Case 'upgrade-running'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    $engine = Start-Engine
    Assert (Test-Alive $engine) 'dummy engine did not start'
    Clear-CallLog
    Invoke-Installer
    Assert-Rc 0 'upgrade with a running engine'
    Assert (Get-Called "Stop-Process [$engine]") "engine not stopped by pid: $(Get-CallLog)"
    Start-Sleep -Milliseconds 300
    Assert (-not (Test-Alive $engine)) 'engine still running'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'not upgraded'
    Assert (@(Get-ChildItem -LiteralPath $InstallDir -Filter '*.old').Count -eq 0) '*.old left after a stopped engine'
    Assert-Out 'the Nestwork engine was stopped; the Nestwork app starts it again when it does not answer' 'restart hint'
    Assert (-not ($script:Out -match 'other Nestwork program')) 'engine counted as another program'
    Pass 'running_engine_stopped_by_pid_and_replaced'

    New-Case 'upgrade-shell'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    $other = Start-Engine 'shell'
    Invoke-Installer
    Assert-Rc 0 'upgrade with a nestwork shell running'
    Assert (-not (Test-Alive $other)) 'nestwork shell still running'
    Assert-Out 'stopped 1 other Nestwork program\(s\) that ran from' 'other-program message'
    Assert (-not ($script:Out -match 'engine was stopped')) "a shell reported as the engine: $($script:Out)"
    Pass 'stopped_program_named_engine_only_for_nestwork_daemon'

    New-Case 'upgrade-in-use'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    $engine = Start-Engine
    Set-State 'stop-fails' '1'
    Invoke-Installer
    Assert-Rc 0 'upgrade with an engine that does not stop'
    Assert (Test-Alive $engine) 'engine stopped although Stop-Process failed'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'running exe not replaced'
    Assert (Test-Path -LiteralPath "$Exe.old") 'running exe not renamed to .old'
    Assert-Out 'still in use' 'in-use warning'
    Microsoft.PowerShell.Management\Stop-Process -Id $engine -Force
    Wait-Process -Id $engine -Timeout 10 -ErrorAction SilentlyContinue
    Invoke-Installer
    Assert-Rc 0 'next run'
    Assert (-not (Test-Path -LiteralPath "$Exe.old")) '*.old not removed on the next run'
    Pass 'running_engine_renamed_and_replaced_old_removed_next_run'

    New-Case 'downgrade'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$New.ps1")
    Invoke-Installer
    Assert-Rc 0 'downgrade'
    Assert-Out "Nestwork $New is installed; going back to $V" 'downgrade warning'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'downgrade did not install'
    Pass 'downgrade_allowed_with_warning'

    # -- The tray app -------------------------------------------------------------
    # Upgrade with the app and its engine running: both stopped by pid, both
    # programs replaced, the app started again. Open at login stays as the
    # person left it (turned off in the app's menu here).
    New-Case 'app-upgrade-running'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    Assert-Rc 0 'install old'
    Remove-RunData
    $tray = Start-Program $AppExe ''
    $appEngine = Start-Program $AppExe '--engine'
    Assert ((Test-Alive $tray) -and (Test-Alive $appEngine)) 'dummy app did not start'
    Clear-CallLog
    Invoke-Installer
    Assert-Rc 0 'upgrade with the app running'
    Assert ((Get-Called "Stop-Process [$tray]") -and (Get-Called "Stop-Process [$appEngine]")) "app not stopped by pid: $(Get-CallLog)"
    Assert ((Get-CallLog).IndexOf("Stop-Process [$tray]") -lt (Get-CallLog).IndexOf("Stop-Process [$appEngine]")) "the engine was stopped before the tray app: $(Get-CallLog)"
    Start-Sleep -Milliseconds 300
    Assert (-not (Test-Alive $tray) -and -not (Test-Alive $appEngine)) 'app still running'
    Assert ((Get-AppVersionText) -ceq "Nestwork $V" -and (Get-InstalledVersion) -ceq "nestwork $V") 'not upgraded'
    Assert (@(Get-ChildItem -LiteralPath $InstallDir -Filter '*.old').Count -eq 0) '*.old left after a stopped app'
    Assert-Out 'the Nestwork engine was stopped; the Nestwork app starts it again when it does not answer' 'engine of the app counted as an engine'
    Assert (-not ($script:Out -match 'other Nestwork program|app was stopped')) "app counted wrongly: $($script:Out)"
    Assert ($null -eq (Get-RunData)) "an upgrade turned Open at login back on: [$(Get-RunData)]"
    Assert (Get-Called "Start-NestworkApp [$AppExe]") 'app not started after the upgrade'
    Pass 'running_app_and_its_engine_stopped_by_pid_and_replaced'
    Pass 'tray_app_stopped_before_its_engine'
    Pass 'upgrade_keeps_open_at_login_as_chosen'
    # -NoStart after stopping the app: says how to start it again.
    $tray = Start-Program $AppExe ''
    Clear-CallLog
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$New.ps1") @('-NoStart')
    Assert-Rc 0 'upgrade with -NoStart'
    Assert-Out 'the Nestwork app was stopped; start it again from the Start menu' 'app stopped, not started'
    Assert-Out 'the Nestwork app was not started \(-NoStart\)' '-NoStart message'
    Assert (-not (Get-Called "Start-NestworkApp [$AppExe]")) "-NoStart started the app: $(Get-CallLog)"

    # The first install of the app over a CLI-only install (0.2.0 to 0.2.2):
    # Open at login is turned on then.
    New-Case 'app-first-over-cli'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    Remove-RunData
    Remove-Item -LiteralPath $AppExe
    Invoke-Installer
    Assert-Rc 0 'upgrade from a CLI-only install'
    Assert ((Get-RunData) -ceq "`"$AppExe`" --autostart") "Open at login not turned on with the first app: [$(Get-RunData)]"
    Pass 'first_app_install_turns_on_open_at_login'
    # Same version with the app missing: put back (not "already installed").
    Remove-Item -LiteralPath $AppExe
    Invoke-Installer
    Assert-Rc 0 'same version, app missing'
    Assert ((Get-AppVersionText) -ceq "Nestwork $V") 'missing app not put back'
    Assert (-not ($script:Out -match 'already installed')) 'app missing reported as installed'
    Pass 'missing_app_is_put_back'

    # The app could not be stopped: renamed aside, replaced; the person is
    # told to restart it, and it is not started (the old one holds the lock).
    New-Case 'app-in-use'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    $tray = Start-Program $AppExe ''
    Set-State 'stop-fails' '1'
    Clear-CallLog
    Invoke-Installer
    Assert-Rc 0 'upgrade with an app that does not stop'
    Assert (Test-Alive $tray) 'app stopped although Stop-Process failed'
    Assert ((Get-AppVersionText) -ceq "Nestwork $V") 'running app not replaced'
    Assert (Test-Path -LiteralPath "$AppExe.old") 'running app not renamed to .old'
    Assert-Out 'the old nestwork-app.exe is still in use' 'in-use warning'
    Assert-Out 'a Nestwork app from this folder could not be stopped and still runs the old version; restart the Nestwork app to use the new version' 'restart hint'
    Assert (-not (Get-Called 'Start-NestworkApp')) "app started while the old one runs: $(Get-CallLog)"
    Microsoft.PowerShell.Management\Stop-Process -Id $tray -Force
    Wait-Process -Id $tray -Timeout 10 -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path -Path $State -ChildPath 'stop-fails')
    Invoke-Installer
    Assert-Rc 0 'next run'
    Assert (-not (Test-Path -LiteralPath "$AppExe.old")) 'nestwork-app.exe.old not removed on the next run'
    Pass 'running_app_renamed_replaced_and_restart_hint'

    # Only the app's engine survived: the old file stays, but no tray app
    # runs, so the new app is started (no restart hint).
    New-Case 'app-engine-survives'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    $appEngine = Start-Program $AppExe '--engine'
    Set-State 'stop-fails' '1'
    Clear-CallLog
    Invoke-Installer
    Assert-Rc 0 'upgrade with an engine that does not stop'
    Assert (Test-Path -LiteralPath "$AppExe.old") 'the engine''s exe not renamed to .old'
    Assert-Out 'the old nestwork-app.exe is still in use; it stays as .* until the next time the installer runs' 'old file in use'
    Assert (-not ($script:Out -match 'could not be stopped and still runs')) "restart hint without a tray app: $($script:Out)"
    Assert (Get-Called "Start-NestworkApp [$AppExe]") "app not started when only its engine survived: $(Get-CallLog)"
    Microsoft.PowerShell.Management\Stop-Process -Id $appEngine -Force
    Pass 'engine_only_survivor_still_starts_the_new_app'

    # The old file is held by a process that is not this install's (here a
    # program of "another account"): nothing to stop, the new app starts.
    New-Case 'app-old-locked'
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath "install-$Old.ps1")
    $holder = Start-Program $AppExe ''
    Set-State 'sid' 'S-1-5-21-9-9-9-1001'
    Clear-CallLog
    Invoke-Installer
    Assert-Rc 0 'upgrade with the old app file locked'
    Assert (-not (Get-Called 'Stop-Process')) "stopped another account's program: $(Get-CallLog)"
    Assert ((Get-AppVersionText) -ceq "Nestwork $V" -and (Test-Path -LiteralPath "$AppExe.old")) 'locked app not replaced'
    Assert-Out 'the old nestwork-app.exe is still in use' 'locked .old warning'
    Assert (-not ($script:Out -match 'could not be stopped and still runs')) "restart hint with no tray app of ours: $($script:Out)"
    Assert (Get-Called "Start-NestworkApp [$AppExe]") 'app not started with a locked .old'
    Microsoft.PowerShell.Management\Stop-Process -Id $holder -Force
    Pass 'locked_old_file_without_our_process_still_starts_the_new_app'

    # APPDATA unusable (unset, relative, missing): no shortcut, one warning,
    # the install and the uninstall go on.
    foreach ($ad in @($null, 'roaming', 'C:\no\such\folder\nwt')) {
        New-Case 'appdata-unusable'
        Invoke-Installer $null @() @{ APPDATA = $ad }
        Assert-Rc 0 "install with APPDATA [$ad]"
        Assert-Out 'APPDATA is not set to a folder, so no Start menu shortcut was added' "APPDATA [$ad] warning"
        Assert ((Get-InstalledVersion) -ceq "nestwork $V" -and (Get-RunData) -ceq "`"$AppExe`" --autostart") "APPDATA [$ad] stopped the install"
        Assert (@(Get-ChildItem -LiteralPath $AppDataDir -Force).Count -eq 0) "APPDATA [$ad]: something written to the case's APPDATA"
        Invoke-Installer $null @('-Uninstall') @{ APPDATA = $ad }
        Assert-Rc 0 "uninstall with APPDATA [$ad]"
        Assert-Out 'the Start menu shortcut \(if any\) was not looked for' "APPDATA [$ad] uninstall warning"
        Assert (-not (Test-Path -LiteralPath $InstallDir) -and $null -eq (Get-RunData)) "APPDATA [$ad] stopped the uninstall"
    }
    Pass 'unusable_appdata_skips_the_shortcut_only'

    # What the start showed: exit 0 at once is another app holding the lock;
    # another code is a failure with the log named.
    New-Case 'app-exits'
    Set-State 'app-exit' '0'
    Invoke-Installer
    Assert-Rc 0 'app already running'
    Assert-Out 'the Nestwork app just started exited at once \(exit 0\), as it does when a Nestwork app already runs for your account' 'exit 0 message'
    Assert (-not ($script:Out -match 'started the Nestwork app')) 'exit 0 reported as started'
    Set-State 'app-exit' '1'
    Invoke-Installer
    Assert-Rc 0 'app exits 1'
    Assert-Out 'the Nestwork app stopped within 2 s \(exited 1\); its log is .*Nestwork\\Logs\\app\.log' 'exit 1 warning'
    Pass 'app_start_says_only_what_it_saw'

    # -NoAutostart / -NoStart, as switches and variables.
    foreach ($how in @(@{ A = @('-NoAutostart', '-NoStart'); E = $null }, @{ A = @(); E = @{ NESTWORK_NO_AUTOSTART = '1'; NESTWORK_NO_START = '1' } })) {
        New-Case 'no-autostart'
        Invoke-Installer $null $how.A $how.E
        Assert-Rc 0 "-NoAutostart -NoStart $($how.A)"
        Assert ($null -eq (Get-RunData) -and -not (Test-Path -LiteralPath $RunKey)) "-NoAutostart wrote the Run value: [$(Get-RunData)]"
        Assert-Out 'Open at login was not turned on \(-NoAutostart\)' '-NoAutostart message'
        Assert (-not (Get-Called 'Start-NestworkApp')) "-NoStart started the app: $(Get-CallLog)"
        Assert-Out 'the Nestwork app was not started \(-NoStart\); start Nestwork from the Start menu' '-NoStart message'
        Assert ((Get-Lnk).Target -eq $AppExe) '-NoAutostart -NoStart: no shortcut'
    }
    Pass 'no_autostart_and_no_start'

    # No desktop to show the app on, or it does not start: said, exit 0.
    New-Case 'no-desktop'
    Set-State 'no-desktop' '1'
    Invoke-Installer
    Assert-Rc 0 'no desktop'
    Assert-Out 'the Nestwork app was not started: this session has no desktop' 'no-desktop message'
    New-Case 'start-fails'
    Set-State 'start-fails' '1'
    Invoke-Installer
    Assert-Rc 0 'app start fails'
    Assert-Out 'could not start .*nestwork-app\.exe \(test: the app did not start\); start Nestwork from the Start menu' 'start failure warning'
    Pass 'app_start_failure_or_no_desktop_is_said'

    # A Nestwork value Nestwork did not write: never changed or removed (the
    # app's rule), on install and on uninstall. Not REG_SZ is foreign too.
    foreach ($f in @(@{ Data = 'C:\Tools\other.exe /tray'; Kind = 'String' }, @{ Data = '"C:\x\nestwork-app.exe"  --autostart'; Kind = 'String' }, @{ Data = 'X'; Kind = 'ExpandString' })) {
        New-Case 'run-foreign'
        if ($f.Kind -ceq 'ExpandString') {
            $f.Data = "`"$AppExe`" --autostart"
        }
        Set-RunData $f.Data $f.Kind
        Invoke-Installer
        Assert-Rc 0 "foreign Run value [$($f.Data)] $($f.Kind)"
        Assert ((Get-RunData) -ceq $f.Data -and (Get-RunKind) -ceq $f.Kind) "foreign Run value changed: [$(Get-RunData)] $(Get-RunKind)"
        Assert-Out 'your Run key has a Nestwork value that Nestwork did not write; it was left alone, so Open at login stays off' 'foreign warning'
        Invoke-Installer $null @('-Uninstall')
        Assert-Rc 0 'uninstall with a foreign Run value'
        Assert ((Get-RunData) -ceq $f.Data -and (Get-RunKind) -ceq $f.Kind) 'uninstall removed a foreign Run value'
        Assert-Out 'kept the Nestwork value in your Run key: Nestwork did not write it' 'foreign kept on uninstall'
    }
    Pass 'foreign_run_value_never_changed_or_removed'

    # A value of ours naming another nestwork-app.exe: the first install
    # points it here (as the app does); uninstall leaves one that names
    # another copy.
    New-Case 'run-stale'
    $otherApp = 'D:\Old\NESTWORK-APP.EXE'
    Set-RunData "`"$otherApp`" --autostart" 'String'
    Invoke-Installer
    Assert-Rc 0 'stale Run value'
    Assert ((Get-RunData) -ceq "`"$AppExe`" --autostart") "stale value not repointed: [$(Get-RunData)]"
    Assert-Out ([regex]::Escape("Open at login now starts $AppExe (it started $otherApp)")) 'stale message'
    Set-RunData "`"$otherApp`" --autostart" 'String'
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall with another copy''s value'
    Assert ((Get-RunData) -ceq "`"$otherApp`" --autostart") 'uninstall removed another copy''s Open at login'
    Assert-Out ([regex]::Escape("kept Open at login: it starts $otherApp, not $AppExe")) 'other copy kept'
    Pass 'run_value_of_another_copy_repointed_on_first_install_kept_on_uninstall'

    # Uninstall removes the shortcut and Open at login when they are ours;
    # a shortcut to something else is left, on install and on uninstall.
    New-Case 'app-uninstall'
    Invoke-Installer
    $tray = Start-Program $AppExe ''
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall with the app'
    Assert (-not (Test-Alive $tray)) 'uninstall did not stop the app'
    Assert (-not (Test-Path -LiteralPath $Lnk) -and $null -eq (Get-RunData)) "uninstall left the shortcut or Run value: [$(Get-RunData)]"
    Assert-Out 'removed Nestwork from your Start menu' 'shortcut removal message'
    Assert-Out 'removed Open at login' 'Run value removal message'
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall twice'
    Assert-Out 'Nestwork was not installed here' 'uninstall twice'
    New-Case 'lnk-foreign'
    $elsewhere = Join-Path -Path $C -ChildPath 'other.exe'
    Write-Text $elsewhere 'x'
    New-Lnk $Lnk $elsewhere
    Invoke-Installer
    Assert-Rc 0 'install with a foreign shortcut'
    Assert ((Get-Lnk).Target -eq $elsewhere) 'foreign shortcut replaced'
    Assert-Out 'Nestwork\.lnk is there and does not start .*; it was left alone' 'foreign shortcut warning'
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall with a foreign shortcut'
    Assert ((Test-Path -LiteralPath $Lnk) -and (Get-Lnk).Target -eq $elsewhere) 'uninstall removed a foreign shortcut'
    Assert-Out 'kept .*Nestwork\.lnk: it does not start' 'foreign shortcut kept'
    Pass 'uninstall_removes_our_shortcut_and_run_value'
    Pass 'foreign_shortcut_left_alone'

    # The installer's Run value rules are the app's (nest-ui agents/windows.rs):
    # the same constants, the same command, the same parse.
    $winRs = [IO.File]::ReadAllText((Join-Path -Path $Root -ChildPath 'crates\nest-ui\src\agents\windows.rs'))
    function Get-RsConst([string]$Name) {
        $m = [regex]::Match($winRs, "(?m)^pub const ${Name}: [^=]+= (.+);\r?$")
        Assert $m.Success "windows.rs has no $Name"
        $m.Groups[1].Value
    }
    Assert ((Get-RsConst 'RUN_KEY') -ceq 'r"Software\Microsoft\Windows\CurrentVersion\Run"') 'RUN_KEY'
    Assert ($prodText.Contains("        'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'")) 'install.ps1 Run key'
    Assert ($tplText.Contains("    `$RunValue = $((Get-RsConst 'RUN_VALUE').Replace('"', "'"))`n")) 'RUN_VALUE'
    Assert ($tplText.Contains("    `$AutostartArg = $((Get-RsConst 'AUTOSTART_ARG').Replace('"', "'"))`n")) 'AUTOSTART_ARG'
    Assert ($tplText.Contains("    `$AppExeName = $((Get-RsConst 'APP_EXE_NAME').Replace('"', "'"))`n")) 'APP_EXE_NAME'
    Assert ($tplText.Contains("    `$MaxRunCommand = $(Get-RsConst 'MAX_RUN_COMMAND')`n")) 'MAX_RUN_COMMAND'
    Assert ((Get-RsConst 'MAX_RUN_VALUE_BYTES') -ceq '64 * 1024' -and $tplText.Contains("    `$MaxRunValueBytes = 65536`n")) 'MAX_RUN_VALUE_BYTES'
    $ast = [Management.Automation.Language.Parser]::ParseInput($prodText, [ref]$null, [ref]$null)
    foreach ($name in @('Test-DrivePath', 'Get-RunCommand', 'Get-RunValueExe')) {
        $fn = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -ceq $name }, $true))
        Assert ($fn.Count -eq 1) "$name in the release install.ps1"
        . ([scriptblock]::Create($fn[0].Extent.Text))
    }
    # What those functions read from the installer's scope.
    Set-Variable -Name AutostartArg -Value '--autostart'
    Set-Variable -Name AppExeName -Value 'nestwork-app.exe'
    Set-Variable -Name MaxRunCommand -Value 260
    $rsExe = 'C:\Users\me\AppData\Local\Programs\Nestwork\nestwork-app.exe'
    Assert ((Get-RunCommand $rsExe) -ceq "`"$rsExe`" --autostart") 'run_command'
    Assert ((Get-RunCommand 'D:/Apps/nestwork-app.exe') -ceq '"D:/Apps/nestwork-app.exe" --autostart') 'run_command, slashes'
    foreach ($p in @('\\server\share\nestwork-app.exe', '\\?\C:\Nestwork\nestwork-app.exe', 'C:nestwork-app.exe', 'nestwork-app.exe', "C:\a`"b\nestwork-app.exe", "C:\a`nb\nestwork-app.exe")) {
        Assert ((Get-RunCommand $p) -ceq '') "run_command took [$p]"
    }
    $fits = 'C:\' + ('a' * (260 - 14 - 20)) + '\nestwork-app.exe'
    Assert ((Get-RunCommand $fits).Length -eq 260) 'a 260-character command'
    Assert ((Get-RunCommand ('C:\' + ('a' * (260 - 14 - 19)) + '\nestwork-app.exe')) -ceq '') 'a 261-character command'
    Assert ((Get-RunValueExe "`"$rsExe`" --autostart") -ceq $rsExe) 'parse ours'
    Assert ((Get-RunValueExe '"D:\Apps\NESTWORK-APP.EXE" --autostart') -ceq 'D:\Apps\NESTWORK-APP.EXE') 'parse, any case'
    foreach ($other in @('', $rsExe, "`"$rsExe`"", "`"$rsExe`" --autostart --engine", "`"$rsExe`"  --autostart", "$rsExe --autostart", '"C:\x\other.exe" --autostart', '"C:\x\nestwork-app.exe.bak" --autostart', '"nestwork-app.exe" --autostart', "'C:\x\nestwork-app.exe' --autostart", "`"\\server\share\nestwork-app.exe`" --autostart", ("`"C:\x\ne" + [char]0x17F + "twork-app.exe`" --autostart"), "`"$rsExe`" --autostart`n")) {
        Assert ((Get-RunValueExe $other) -ceq '') "parse took [$other]"
    }
    Pass 'run_value_rules_match_the_app'

    New-Case 'mismatch'
    $before = Get-Snapshot
    Invoke-Installer (Join-Path -Path $Tmp -ChildPath 'install-bad.ps1')
    Assert-Rc 1 'hash mismatch'
    Assert-Out 'does not match the SHA-256 in this installer; nothing was installed' 'hash mismatch'
    Assert (-not (Test-Path -LiteralPath $InstallDir)) 'hash mismatch installed something'
    Assert-Unchanged $before 'hash mismatch left files'
    Assert ($null -eq (Get-UserPathValue)) 'hash mismatch changed PATH'
    Assert (-not (Test-Path -LiteralPath $RunKey) -and -not (Get-Called 'Start-NestworkApp')) 'hash mismatch wrote Open at login or started the app'
    Pass 'hash_mismatch_installs_nothing'

    New-Case 'elevated'
    Set-State 'elevated' '1'
    $before = Get-Snapshot
    foreach ($a in @(@(), @('-Uninstall'), @('-WithRayfish'))) {
        Invoke-Installer $null $a
        Assert-Rc 1 "elevated $a"
        Assert-Out 'runs as administrator.*Open a normal PowerShell window' "elevated hint $a"
    }
    Assert-Unchanged $before "elevated run changed something: $(Get-CallLog)"
    Assert ((Get-CallLog) -eq '') "elevated run changed something: $(Get-CallLog)"
    Assert (-not (Test-Path -LiteralPath $RunKey)) 'elevated run wrote Open at login'
    Pass 'elevated_refused_with_hint'

    New-Case 'arm64' 'Arm64'
    Invoke-Installer
    Assert-Rc 0 'ARM64'
    Assert-Out 'Windows on ARM: installing the x64 build' 'ARM64 note'
    Assert (Get-Called "nestwork-v$V-windows-x86_64.zip") 'ARM64 did not get the x64 build'
    foreach ($arch in @('X86', 'Arm')) {
        New-Case "arch-$arch" $arch
        $before = Get-Snapshot
        Invoke-Installer
        Assert-Rc 1 "arch $arch"
        Assert-Out 'is not supported' "arch $arch"
        Assert-Unchanged $before "arch $arch changed something"
        Assert ((Get-CallLog) -eq '') "arch $arch changed something"
    }
    Pass 'arm64_gets_x64_with_note_others_refused'

    New-Case 'usage'
    $before = Get-Snapshot
    foreach ($u in @(@{ A = @('-Purge') }, @{ A = @('-Yes') }, @{ A = @('-Uninstall', '-WithRayfish') }, @{ A = @(); E = @{ NESTWORK_UNINSTALL = 'yes' } }, @{ A = @(); E = @{ NESTWORK_PURGE = '1' } }, @{ A = @(); E = @{ NESTWORK_YES = '1' } }, @{ A = @('-Uninstall', '-Purge'); E = @{ NESTWORK_YES = 'y' } }, @{ A = @('-Uninstall', '-NoStart') }, @{ A = @('-Uninstall', '-NoAutostart') }, @{ A = @('-Uninstall'); E = @{ NESTWORK_NO_START = '1' } }, @{ A = @(); E = @{ NESTWORK_NO_AUTOSTART = 'true' } })) {
        $ea = $null
        if ($u.ContainsKey('E')) {
            $ea = $u.E
        }
        Invoke-Installer $null $u.A $ea
        Assert-Rc 2 "usage $($u.A) $($ea | Out-String)"
    }
    Assert-Unchanged $before 'usage errors changed something'
    Assert ((Get-CallLog) -eq '') 'usage errors changed something'
    Assert (-not (Test-Path -LiteralPath $RunKey)) 'usage errors wrote Open at login'
    Pass 'usage_errors_exit_2_nothing_written'

    # -- Uninstall -----------------------------------------------------------------
    New-Case 'uninstall'
    Invoke-Installer
    $data = Join-Path -Path $UserProfileDir -ChildPath '.nestwork'
    $null = New-Item -ItemType Directory -Path (Join-Path -Path $data -ChildPath 'run') -Force
    Write-Text (Join-Path -Path $data -ChildPath 'identity.key') 'key'
    $engine = Start-Engine
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall'
    Assert (-not (Test-Alive $engine)) 'uninstall did not stop the engine'
    Assert (-not (Test-Path -LiteralPath $InstallDir)) 'uninstall left the install folder'
    Assert ((Get-UserPathValue).Value -ceq '') "uninstall left the PATH entry: $((Get-UserPathValue).Value)"
    Assert (Test-Path -LiteralPath (Join-Path -Path $data -ChildPath 'identity.key')) 'uninstall removed the data'
    Assert-Out 'kept .*\.nestwork' 'kept message'
    Assert-Out 'Rayfish stays installed' 'Rayfish hint'
    # The rule may be there (unknown): its removal, printed, never run.
    Set-State 'mesh-rule' 'present'
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall twice'
    Assert-Out 'Nestwork was not installed here' 'uninstall twice'
    Assert-Out 'the Windows Firewall rule Nestwork-Mesh-In stays' 'rule removal hint'
    Assert ((Get-OutText).Contains($UnruleBlock)) "rule removal block not printed: $($script:Out)"
    # Could not check (a standard account may not read the rules): the
    # removal, printed with "if it is".
    Set-State 'mesh-rule' 'unknown'
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall, rule unknown'
    Assert-Out 'may still be there \(the installer could not check\)\. To remove it if it is:' 'unknown rule removal hint'
    Assert ((Get-OutText).Contains($UnruleBlock)) "rule removal block not printed when unknown: $($script:Out)"
    Set-State 'mesh-rule' 'missing'
    Invoke-Installer $null @('-Uninstall')
    Assert-Rc 0 'uninstall three times'
    Assert (-not (Get-OutText).Contains($UnruleText.TrimEnd("`n"))) 'removal block printed although no rule is there'
    Assert (-not (Get-Called 'NetFirewallRule')) 'a firewall cmdlet ran on uninstall'
    Pass 'uninstall_keeps_data'
    Pass 'uninstall_twice_no_error'
    Pass 'uninstall_prints_the_rule_removal'

    New-Case 'purge'
    Invoke-Installer
    $data = Join-Path -Path $UserProfileDir -ChildPath '.nestwork'
    $outside = Join-Path -Path $C -ChildPath 'outside'
    $null = New-Item -ItemType Directory -Path $outside
    Write-Text (Join-Path -Path $outside -ChildPath 'keep.txt') 'keep'
    $null = New-Item -ItemType Directory -Path $data
    Write-Text (Join-Path -Path $data -ChildPath 'identity.key') 'key'
    $null = New-Item -ItemType Junction -Path (Join-Path -Path $data -ChildPath 'link') -Target $outside
    Invoke-Installer $null @('-Uninstall', '-Purge', '-Yes') @{ NEST_HOME = (Join-Path -Path $C -ChildPath 'elsewhere') }
    Assert-Rc 0 'purge'
    Assert (-not (Get-Called 'Read-Answer')) '-Yes still asked'
    Assert (-not (Test-Path -LiteralPath $data) -and -not (Test-Path -LiteralPath $InstallDir)) 'purge kept files'
    Assert (Test-Path -LiteralPath (Join-Path -Path $outside -ChildPath 'keep.txt')) 'purge followed a junction'
    Assert-Out 'NEST_HOME is set; .* was not deleted' 'NEST_HOME note'
    Pass 'purge_deletes_data_not_what_links_point_to'

    # -Purge asks first, like install.sh --purge; without a console it refuses.
    New-Case 'purge-ask'
    Invoke-Installer
    $data = Join-Path -Path $UserProfileDir -ChildPath '.nestwork'
    $null = New-Item -ItemType Directory -Path $data
    Write-Text (Join-Path -Path $data -ChildPath 'identity.key') 'key'
    $engine = Start-Engine
    Clear-CallLog
    $before = Get-Snapshot
    Invoke-Installer $null @('-Uninstall', '-Purge')
    Assert-Rc 1 'purge without a console'
    Assert-Out '-Purge deletes .*\.nestwork and cannot ask here \(no console\); add -Yes' 'purge without a console'
    Assert-Unchanged $before 'purge without a console removed something'
    Assert ((Test-Alive $engine) -and -not (Get-Called 'Stop-Process') -and -not (Get-Called 'Read-Answer')) "purge without a console went on: $(Get-CallLog)"
    Set-State 'can-ask' '1'
    Invoke-Installer $null @('-Uninstall', '-Purge')
    Assert-Rc 1 'purge where the host cannot read an answer'
    Assert-Out 'cannot ask here' 'purge where the host cannot read an answer'
    foreach ($no in @('n', '', 'yes please', 'Yes')) {
        Set-State 'answer' $no
        Clear-CallLog
        Invoke-Installer $null @('-Uninstall', '-Purge')
        Assert-Rc 1 "purge answered '$no'"
        Assert-Out 'not confirmed; nothing was removed' "purge answered '$no'"
        Assert (Get-Called "Read-Answer [nestwork-install: delete $data (this machine's engine key, approvals, known peers)? [y/N]]") "purge question: $(Get-CallLog)"
        Assert-Unchanged $before "purge answered '$no' removed something"
    }
    Assert (Test-Alive $engine) 'a refused purge stopped the engine'
    Set-State 'answer' "y`n"
    Invoke-Installer $null @('-Uninstall', '-Purge')
    Assert-Rc 0 'purge answered y'
    Assert (-not (Test-Path -LiteralPath $data) -and -not (Test-Path -LiteralPath $InstallDir)) 'purge answered y kept files'
    New-Case 'purge-env-yes'
    Invoke-Installer
    $data = Join-Path -Path $UserProfileDir -ChildPath '.nestwork'
    $null = New-Item -ItemType Directory -Path $data
    Invoke-Installer $null @() @{ NESTWORK_UNINSTALL = '1'; NESTWORK_PURGE = '1'; NESTWORK_YES = '1' }
    Assert-Rc 0 'NESTWORK_YES=1'
    Assert (-not (Test-Path -LiteralPath $data) -and -not (Get-Called 'Read-Answer')) 'NESTWORK_YES=1 is not -Yes'
    Pass 'purge_asks_first_and_refuses_without_a_console'

    New-Case 'env-options'
    Invoke-Installer
    $data = Join-Path -Path $UserProfileDir -ChildPath '.nestwork'
    $null = New-Item -ItemType Directory -Path $data
    Invoke-Installer $null @() @{ NESTWORK_UNINSTALL = '1' }
    Assert-Rc 0 'NESTWORK_UNINSTALL=1'
    Assert (-not (Test-Path -LiteralPath $InstallDir) -and (Test-Path -LiteralPath $data)) 'NESTWORK_UNINSTALL=1 is not -Uninstall'
    Invoke-Installer
    Invoke-Installer $null @() @{ NESTWORK_UNINSTALL = '1'; NESTWORK_PURGE = '1'; NESTWORK_YES = '1' }
    Assert-Rc 0 'NESTWORK_PURGE=1'
    Assert (-not (Test-Path -LiteralPath $data)) 'NESTWORK_PURGE=1 is not -Purge'
    Invoke-Installer $null @() @{ NESTWORK_WITH_RAYFISH = '1' }
    Assert-Rc 0 'NESTWORK_WITH_RAYFISH=1'
    Assert (Get-Called 'Invoke-ElevatedPowerShell') 'NESTWORK_WITH_RAYFISH=1 is not -WithRayfish'
    Pass 'environment_options_work_like_switches'

    # As `irm | iex` and `& ([scriptblock]::Create(...))` run it: no exit, the
    # code in $LASTEXITCODE, the switches bound.
    New-Case 'scriptblock'
    $sb = "`$t = [IO.File]::ReadAllText('$Inst')"
    Invoke-CaseText ($sb + "`n& ([scriptblock]::Create(`$t)) -Purge`n'after:' + `$LASTEXITCODE`nInvoke-Expression `$t`n'after:' + `$LASTEXITCODE`nexit 0")
    Assert-Rc 0 'scriptblock run'
    Assert-Out 'after:2' 'scriptblock: exit code in $LASTEXITCODE, window kept'
    Assert-Out 'after:0' 'iex install'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'iex did not install'
    Pass 'iex_and_scriptblock_keep_the_window_and_set_lastexitcode'

    # A download cut short: every prefix ending inside the last line (but the
    # whole text without its final newline) and random cuts elsewhere.
    New-Case 'truncated'
    Invoke-Installer
    $full = [IO.File]::ReadAllBytes($Inst)
    $cuts = @()
    for ($i = $full.Length - 30; $i -lt $full.Length - 1; $i++) {
        $cuts += $i
    }
    $rand = New-Object -TypeName System.Random -ArgumentList 7
    for ($i = 0; $i -lt 12; $i++) {
        $cuts += $rand.Next(1, $full.Length - 30)
    }
    $cut = Join-Path -Path $C -ChildPath 'cut.ps1'
    $before = Get-Snapshot
    foreach ($n in $cuts) {
        [IO.File]::WriteAllBytes($cut, $full[0..($n - 1)])
        Clear-CallLog
        Invoke-Installer $cut @('-Uninstall', '-Purge', '-Yes')
        Assert ((Get-CallLog) -eq '') "script cut at byte $n of $($full.Length) ran: $(Get-CallLog)"
        Assert-Unchanged $before "script cut at byte $n changed files"
    }
    Pass 'truncated_script_runs_nothing'

    # -- -WithRayfish --------------------------------------------------------------
    $want = @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand')
    $psPath = Join-Path -Path ([Environment]::GetFolderPath('Windows')) -ChildPath 'System32\WindowsPowerShell\v1.0\powershell.exe'
    if ([Environment]::Is64BitOperatingSystem -and -not [Environment]::Is64BitProcess) {
        $psPath = Join-Path -Path ([Environment]::GetFolderPath('Windows')) -ChildPath 'Sysnative\WindowsPowerShell\v1.0\powershell.exe'
    }
    $rayDir = $null
    function Set-Rayfish([string]$Version, [string]$Status) {
        $script:RayDir = Join-Path -Path $ProgFiles -ChildPath 'Rayfish'
        $null = New-Item -ItemType Directory -Path $RayDir -Force
        Copy-Item -LiteralPath (Join-Path -Path $Fx -ChildPath "ray-$Version.exe") -Destination (Join-Path -Path $RayDir -ChildPath 'ray.exe') -Force
        Set-State 'service' $Status
    }
    function Get-UacMode {
        $lines = [IO.File]::ReadAllLines((Join-Path -Path $State -ChildPath 'uac-args'))
        $m = [regex]::Match((Get-Decoded $lines[6]), "\n\} '([^']*)' '([a-z]+)' \{\n")
        $m.Groups[2].Value
    }

    New-Case 'rayfish-install'
    Set-State 'sid' $Sid
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 '-WithRayfish'
    Assert (([regex]::Matches((Get-CallLog), 'Invoke-ElevatedPowerShell')).Count -eq 1) "UAC launches: $(Get-CallLog)"
    $lines = [IO.File]::ReadAllLines((Join-Path -Path $State -ChildPath 'uac-args'))
    Assert ($lines.Count -eq 7 -and $lines[0] -ceq $psPath) "UAC program: $($lines -join ' | ')"
    Assert ((($lines[1..5]) -join ' ') -ceq ($want -join ' ')) "UAC arguments: $($lines -join ' ')"
    $decoded = Get-Decoded $lines[6]
    $expect = "& {`n" + (Get-CompactText $ElevatedText) + "`n} '$Sid' 'install'" + $RuleArg
    Assert ($decoded -ceq $expect) 'the encoded command is not exactly the compact fixed script, the SID, the mode and the rule'
    Assert (("`"$psPath`" " + ($lines[1..6] -join ' ')).Length -lt 30000) 'command line near the 32767 limit'
    Assert-Out "Rayfish $RayVer is installed and your account may control it" 'Rayfish success message'
    Assert-Out 'Windows Firewall lets your machines in \(rule Nestwork-Mesh-In\)' 'firewall rule message'
    Assert (-not (Get-OutText).Contains($RuleBlock)) 'rule block printed although the elevated run added it'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'Nestwork not installed with -WithRayfish'
    Pass 'with_rayfish_encoded_command_is_the_fixed_script_sid_and_mode'

    New-Case 'rayfish-bad-sid'
    foreach ($bad in @('S-1-5-21-1-2-3', "S-1-5-21-1-2-3-1001' ; calc ; '", 'S-1-5-18', 's-1-5-21-1-2-3-1001', "S-1-5-21-1-2-3-1001`n", 'S-1-5-21-1-2-3-12345678901', "S-1-12-1-1-2-3-4`n", 'S-1-12-1-1-2-3', 'S-1-12-2-1-2-3-4', "S-1-12-1-1-2-3-4' ; calc ; '")) {
        Set-State 'sid' $bad
        Invoke-Installer $null @('-WithRayfish')
        Assert-Rc 1 "bad SID $bad"
        Assert-Out 'your Windows account is not a local, domain or Microsoft Entra ID user account' "bad SID $bad"
        Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) "bad SID $bad launched"
    }
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'Nestwork not installed when the SID is bad'
    Pass 'sid_failing_the_pattern_never_launches'

    # A Microsoft Entra ID (Azure AD) account: S-1-12-1-a-b-c-d (made up).
    New-Case 'rayfish-entra'
    $entra = 'S-1-12-1-1111111111-2222222222-3333333333-4444444444'
    Set-State 'sid' $entra
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'Entra ID SID'
    $lines = [IO.File]::ReadAllLines((Join-Path -Path $State -ChildPath 'uac-args'))
    Assert ((Get-Decoded $lines[6]).Contains("`n} '$entra' 'install' {`n")) 'Entra ID SID not passed'
    Pass 'entra_id_sid_launches'

    New-Case 'rayfish-cancel'
    Set-State 'sid' $Sid
    Set-State 'uac-result' '1223'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 1 'UAC cancelled'
    Assert-Out 'did not get administrator permission' 'UAC cancel message'
    Assert-Out 'Nestwork itself is installed' 'UAC cancel message'
    Assert ((Get-InstalledVersion) -ceq "nestwork $V" -and ((Get-UserPathValue).Value -ceq $InstallDir)) 'Nestwork not installed after a cancelled prompt'
    Pass 'uac_cancelled_message_nonzero_nestwork_installed'

    $logText = [regex]::Escape((Join-Path -Path ([Environment]::GetFolderPath('CommonApplicationData')) -ChildPath 'Nestwork\setup\msiexec.log'))
    foreach ($fc in @(@{ Code = '10'; Text = 'does not match the SHA-256' }, @{ Code = '13'; Text = 'Windows Logs, System' }, @{ Code = '14'; Text = 'giving your account access to Rayfish \(ray set-operator\) failed' }, @{ Code = '19'; Text = "still running after 15 minutes; its log is $logText" }, @{ Code = '20'; Text = "msiexec\) failed; its log is $logText" }, @{ Code = '99'; Text = 'failed \(exit 99\)' })) {
        New-Case "rayfish-fail-$($fc.Code)"
        Set-State 'sid' $Sid
        Set-State 'uac-result' $fc.Code
        Invoke-Installer $null @('-WithRayfish')
        Assert-Rc 1 "elevated exit $($fc.Code)"
        Assert-Out $fc.Text "elevated exit $($fc.Code)"
        Assert (-not (Get-OutText).Contains($RuleText.TrimEnd("`n"))) "elevated exit $($fc.Code): rule block printed although Rayfish was not set up"
    }
    Pass 'elevated_exit_codes_reported'

    # 23: Rayfish was set up, the rule was not. Both are reported; the rule
    # block follows so the person can see why and try again.
    New-Case 'rayfish-rule-fails'
    Set-State 'sid' $Sid
    Set-State 'uac-result' '23'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 1 'elevated exit 23'
    Assert-Out "Rayfish $RayVer is installed and your account may control it" 'Rayfish result after a rule failure'
    Assert-Out 'error: the Windows Firewall rule Nestwork-Mesh-In was not added' 'rule failure message'
    Assert ((Get-OutText).Contains($RuleBlock)) "rule block after a rule failure: $($script:Out)"
    Assert ((Get-InstalledVersion) -ceq "nestwork $V") 'Nestwork not installed after a rule failure'
    Pass 'rule_failure_reported_after_the_rayfish_result'

    New-Case 'rayfish-current'
    Set-State 'sid' $Sid
    Set-Rayfish '0.5.21' 'Running'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'Rayfish current'
    Assert-Out "Rayfish $RayVer is installed and running" 'Rayfish current'
    Assert (-not ($script:Out -match 'could not tell whether')) 'operator hint although Rayfish said "not active" (the operator)'
    Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) 'prompted although Rayfish is current'
    Assert ((Get-OutText).Contains($RuleBlock)) 'no prompt and no rule: the rule block is not printed'
    Set-State 'mesh-rule' 'present'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'Rayfish current, rule present'
    Assert (-not (Get-OutText).Contains($RuleText.TrimEnd("`n"))) 'rule block printed although the rule is there'
    Pass 'rayfish_at_pinned_version_no_prompt'

    # Running, but this account is not its operator: one prompt, grant only.
    New-Case 'rayfish-not-operator'
    Set-State 'sid' $Sid
    Set-Rayfish '0.5.21-noop' 'Running'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'Rayfish current, not the operator'
    Assert-Out 'is running, but your account may not control it yet' 'not-operator message'
    Assert ((Get-UacMode) -ceq 'grant') "not the operator: mode $(Get-UacMode)"
    Assert-Out 'your account may now control Rayfish' 'grant message'
    # Stopped: it is started first; whether the account may control it can
    # only be asked once it runs, so a hint follows (no second prompt).
    New-Case 'rayfish-stopped-not-operator'
    Set-State 'sid' $Sid
    Set-Rayfish '0.5.21-noop' 'Stopped'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'Rayfish stopped, not the operator'
    Assert ((Get-UacMode) -ceq 'start') 'stopped: not started'
    Assert-Out 'your account may not control Rayfish yet; to give it access, run the installer again with -WithRayfish' 'grant hint after start'
    Assert (([regex]::Matches((Get-CallLog), 'Invoke-ElevatedPowerShell')).Count -eq 1) 'more than one prompt'
    # Any other answer (here: the daemon is not running): not taken as
    # "may control it"; no prompt, one plain line on how to give access.
    New-Case 'rayfish-operator-unknown'
    Set-State 'sid' $Sid
    Set-Rayfish '0.5.21-odd' 'Running'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'operator check without a clear answer'
    Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) 'prompted on an unclear operator answer'
    Assert-Out 'could not tell whether your account may control Rayfish' 'unclear operator answer'
    Assert-Out 'set-operator <account> \(it replaces any other account that controlled Rayfish\)' 'set-operator hint'
    New-Case 'rayfish-stopped-operator-unknown'
    Set-State 'sid' $Sid
    Set-Rayfish '0.5.21-odd' 'Stopped'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'started, operator unclear'
    Assert ((Get-UacMode) -ceq 'start') 'stopped, operator unclear: not started'
    Assert-Out 'could not tell whether your account may control Rayfish' 'unclear operator answer after start'
    Pass 'rayfish_operator_checked_read_only_grant_when_not'
    Pass 'rayfish_operator_unclear_answer_hint_no_prompt'

    New-Case 'rayfish-unreadable'
    Set-State 'sid' $Sid
    Set-Rayfish 'bad' 'Running'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 1 'Rayfish version unreadable'
    Assert-Out 'cannot read the version of .*ray\.exe; Rayfish was not changed\. Nestwork itself is installed\.' 'unreadable version message'
    Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) 'prompted although the version is unreadable'
    Pass 'rayfish_version_unreadable_exits_1'

    foreach ($rk in @(@{ V = '0.5.20'; S = 'Running'; Mode = 'update' }, @{ V = '0.5.21'; S = 'Stopped'; Mode = 'start' }, @{ V = '0.6.0'; S = 'Stopped'; Mode = 'start' })) {
        New-Case "rayfish-$($rk.V)-$($rk.S)"
        Set-State 'sid' $Sid
        Set-Rayfish $rk.V $rk.S
        Invoke-Installer $null @('-WithRayfish')
        Assert-Rc 0 "Rayfish $($rk.V) $($rk.S)"
        Assert ((Get-UacMode) -ceq $rk.Mode) "Rayfish $($rk.V) $($rk.S): mode $(Get-UacMode), want $($rk.Mode)"
    }
    New-Case 'rayfish-newer'
    Set-State 'sid' $Sid
    Set-Rayfish '0.6.0' 'Running'
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 0 'Rayfish newer'
    Assert-Out 'newer than 0.5.21' 'newer warning'
    Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) 'prompted to downgrade Rayfish'
    New-Case 'rayfish-partial'
    Set-State 'sid' $Sid
    Set-State 'service' 'Stopped'
    Invoke-Installer $null @('-WithRayfish')
    Assert ((Get-UacMode) -ceq 'install') 'service without ray.exe: not reinstalled'
    New-Case 'rayfish-arm64' 'Arm64'
    Set-State 'sid' $Sid
    Invoke-Installer $null @('-WithRayfish')
    Assert-Rc 1 'Rayfish on ARM64'
    Assert (-not (Get-Called 'Invoke-ElevatedPowerShell')) 'prompted on ARM64'
    Pass 'rayfish_older_updates_stopped_starts_newer_never_downgraded'

    # -- The elevated script, unelevated, every privileged command shadowed ------
    $realSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $realAccount = (New-Object -TypeName System.Security.Principal.SecurityIdentifier -ArgumentList $realSid).Translate([Security.Principal.NTAccount]).Value
    $marker = "# -- end of constants --`n"
    Assert ($ElevatedText.Contains($marker)) 'constants marker'
    $payload = Join-Path -Path $Fx -ChildPath 'msi-payload'
    Write-Text $payload 'not really an MSI'
    $payloadPin = "`$MsiSha256 = '$(Get-Sha256 $payload)'"
    $adminSddl = 'O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)'
    # The MSI comes from http-server.exe on 127.0.0.1 (the script's own
    # HttpClient download runs); slow sends a byte a second.
    function Start-Server([string]$Mode) {
        $portFile = Join-Path -Path $Fx -ChildPath "port-$Mode"
        $p = Start-Process -FilePath (Join-Path -Path $Fx -ChildPath 'http-server.exe') -ArgumentList @("`"$portFile`"", "`"$payload`"", $Mode) -PassThru -WindowStyle Hidden
        $script:Started += $p.Id
        for ($i = 0; $i -lt 100; $i++) {
            if ((Test-Path -LiteralPath $portFile) -and [IO.File]::ReadAllText($portFile) -match '^[0-9]+$') {
                return "http://127.0.0.1:$([IO.File]::ReadAllText($portFile))/ray-windows-x86_64.msi"
            }
            Start-Sleep -Milliseconds 100
        }
        Fail "http-server.exe $Mode did not start"
    }
    $fastUrl = Start-Server 'fast'
    $slowUrl = Start-Server 'slow'
    function Invoke-ElevatedCase([string]$CaseSid, [string]$Mode, [string]$Overrides, [switch]$NoRule) {
        $script:PD = Join-Path -Path $C -ChildPath 'ProgramData\Nestwork'
        $script:RayExePath = Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe'
        $o = "`$SetupParent = '$PD'`n`$RayExe = '$RayExePath'`n`$Msiexec = 'C:\fake\System32\msiexec.exe'`n`$Sc = 'C:\fake\System32\sc.exe'`n`$MsiUrl = '$fastUrl'`n`$Elevated = `$true`n`$X64 = `$true`n$Overrides`n"
        $i = $ElevatedText.IndexOf($marker) + $marker.Length
        # Compacted after the overrides go in, as install.ps1 launches it.
        $text = Get-CompactText ($ElevatedText.Substring(0, $i) + $o + $ElevatedText.Substring($i))
        $rule = $RuleArg
        if ($NoRule) {
            $rule = ''
        }
        Invoke-CaseText ("& {`n" + $text + "`n} '" + $CaseSid.Replace("'", "''") + "' '" + $Mode.Replace("'", "''") + "'" + $rule)
    }
    function Get-FwText {
        $f = Join-Path -Path $State -ChildPath 'fw'
        if (-not (Test-Path -LiteralPath $f)) {
            return ''
        }
        [IO.File]::ReadAllText($f)
    }
    function Get-FwRuleList {
        $f = Join-Path -Path $State -ChildPath 'fw'
        if (Test-Path -LiteralPath $f) {
            foreach ($l in [IO.File]::ReadAllLines($f)) {
                if ($l) { $l | ConvertFrom-Json }
            }
        }
    }
    function Set-FwRuleList([object[]]$Rules) {
        [IO.File]::WriteAllLines((Join-Path -Path $State -ChildPath 'fw'), [string[]]@($Rules | ForEach-Object { $_ | ConvertTo-Json -Compress }))
    }
    # The rule L5's script makes, as the fake store keeps it.
    function Assert-MeshRule([string]$Name) {
        $mine = @(Get-FwRuleList | Where-Object { $_.Name -eq 'Nestwork-Mesh-In' })
        Assert ($mine.Count -eq 1) "${Name}: $($mine.Count) rules named Nestwork-Mesh-In: $(Get-FwText)"
        $r = $mine[0]
        foreach ($kv in @(@('Group', 'Nestwork'), @('Enabled', 'True'), @('Direction', 'Inbound'), @('Action', 'Allow'), @('Profile', 'Any'), @('Protocol', 'Any'), @('LocalAddress', '200::/7'), @('RemoteAddress', '200::/7'), @('EdgeTraversalPolicy', 'Block'))) {
            Assert ([string]$r.($kv[0]) -ceq $kv[1]) "${Name}: rule $($kv[0]) is $($r.($kv[0])), want $($kv[1])"
        }
    }
    function Get-SetupFolder {
        @(Get-ChildItem -LiteralPath "$PD\setup" -Directory -Force -ErrorAction SilentlyContinue)
    }

    New-Case 'elev-install'
    Set-State 'rc-msiexec.exe' '3010'
    Set-State 'msi-creates' (Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe')
    Set-State 'service' 'Running'
    Invoke-ElevatedCase $realSid 'install' $payloadPin
    Assert-Rc 0 'elevated install (msiexec 3010)'
    $calls = Get-CallLog
    Assert ($calls.Contains("Start-Process [C:\fake\System32\msiexec.exe] [/i] [`"$PD\setup\")) "msiexec call: $calls"
    Assert ($calls.Contains("[/qn] [/norestart] [/l*v] [`"$PD\setup\msiexec.log`"] NoNewWindow=True PassThru=True Verb=")) "msiexec flags: $calls"
    Assert ($calls.Contains("Start-Process [$RayExePath] [set-operator] [`"$realAccount`"]")) "set-operator argument: $calls"
    foreach ($d in @($PD, "$PD\setup")) {
        Assert ($calls.Contains("Set-Acl [$d] [$adminSddl]")) "admin-only DACL on ${d}: $calls"
    }
    Assert ($calls -match "Set-Acl \[$([regex]::Escape("$PD\setup\"))[0-9a-f]{32}\] \[$([regex]::Escape($adminSddl))\]") "admin-only DACL on the download folder: $calls"
    Assert (@(Get-SetupFolder).Count -eq 0) 'download folder not removed'
    Assert (-not (Test-Path -LiteralPath "$PD\setup\msiexec.log")) 'msiexec log kept after a good install'
    Assert-MeshRule 'elevated install'
    Assert ($calls.IndexOf('New-NetFirewallRule') -gt $calls.IndexOf('[set-operator]')) "rule added before Rayfish was set up: $calls"
    Assert-Out '(?s)Rayfish is set up.*the Windows Firewall rule Nestwork-Mesh-In lets your machines in' 'Rayfish result, then the rule'
    Pass 'elevated_msiexec_3010_accepted'
    Pass 'elevated_rule_added_after_rayfish'
    Pass 'elevated_set_operator_gets_the_translated_account'
    Pass 'elevated_setup_folder_removed'

    New-Case 'elev-mismatch'
    Invoke-ElevatedCase $realSid 'install' ''
    Assert-Rc 10 'elevated hash mismatch'
    Assert (-not (Get-Called 'msiexec')) 'msiexec ran after a hash mismatch'
    Assert (-not (Get-Called 'NetFirewallRule')) 'firewall rule touched although Rayfish was not set up'
    Assert (@(Get-SetupFolder).Count -eq 0) 'download folder not removed after a mismatch'
    Pass 'elevated_hash_mismatch_no_msiexec'

    # msiexec fails: exit 20 names the log, which stays (admin-only folder).
    New-Case 'elev-msi-fails'
    Set-State 'rc-msiexec.exe' '1603'
    Invoke-ElevatedCase $realSid 'update' $payloadPin
    Assert-Rc 20 'msiexec 1603'
    Assert-Out ([regex]::Escape("its log is $PD\setup\msiexec.log")) 'log path after a failed msiexec'
    Assert (Test-Path -LiteralPath "$PD\setup\msiexec.log") 'msiexec log deleted after a failure'
    Assert (-not (Get-Called 'set-operator')) 'set-operator after a failed msiexec'
    # msiexec still running at its deadline, holding the package open: exit
    # 19 (the cleanup that cannot delete the folder does not change it); the
    # next run removes the folder.
    New-Case 'elev-msi-hangs'
    Set-State 'hang-msiexec.exe' '1'
    Invoke-ElevatedCase $realSid 'install' $payloadPin
    Assert-Rc 19 'msiexec past its deadline'
    Assert-Out ([regex]::Escape("still running after 900 seconds; its log is $PD\setup\msiexec.log")) 'msiexec deadline message'
    Assert-Out 'could not remove' 'held download folder'
    Assert (Test-Path -LiteralPath "$PD\setup\msiexec.log") 'msiexec log deleted at the deadline'
    Assert (@(Get-SetupFolder).Count -eq 1) 'held download folder'
    Remove-Item -LiteralPath (Join-Path -Path $State -ChildPath 'hang-msiexec.exe')
    Set-State 'msi-creates' (Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe')
    Set-State 'service' 'Running'
    Invoke-ElevatedCase $realSid 'install' $payloadPin
    Assert-Rc 0 'install after a timed-out one'
    Assert (@(Get-SetupFolder).Count -eq 0) 'old download folder not removed by the next run'
    Pass 'elevated_msiexec_failure_and_deadline_keep_code_and_log'

    New-Case 'elev-no-network'
    Invoke-ElevatedCase $realSid 'install' ($payloadPin + "`n`$MsiUrl = 'http://127.0.0.1:1/ray-windows-x86_64.msi'")
    Assert-Rc 12 'download failed'
    # One deadline for the whole download, body included.
    New-Case 'elev-slow'
    $t0 = Get-Date
    Invoke-ElevatedCase $realSid 'install' ($payloadPin + "`n`$MsiUrl = '$slowUrl'`n`$DownloadSeconds = 3")
    $took = ((Get-Date) - $t0).TotalSeconds
    Assert-Rc 12 'slow download'
    Assert-Out 'took more than 3 seconds' 'slow download message'
    Assert ($took -lt 15) "slow download not cut at its deadline: $took s for a body sent at 1 byte a second"
    Assert (-not (Get-Called 'msiexec')) 'msiexec after a cut download'
    New-Case 'elev-no-start'
    Set-State 'msi-creates' (Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe')
    Set-State 'service' 'Stopped'
    Invoke-ElevatedCase $realSid 'install' $payloadPin
    Assert-Rc 13 'service never running'
    Assert-Out 'Windows Logs, System' 'service log pointer'
    Assert (([regex]::Matches((Get-CallLog), 'Start-Sleep')).Count -eq 30) 'wait for the service is not bounded to 30 s'
    Pass 'elevated_failures_map_to_their_codes'
    Pass 'elevated_download_has_one_deadline'

    New-Case 'elev-args'
    foreach ($a in @(@{ S = 'S-1-5-21-1-2-3'; M = 'install'; Rc = 17 }, @{ S = "$Sid' ; calc ; '"; M = 'install'; Rc = 17 }, @{ S = "$Sid`n"; M = 'install'; Rc = 17 }, @{ S = "S-1-12-1-1-2-3-4`n"; M = 'install'; Rc = 17 }, @{ S = $Sid; M = 'Install'; Rc = 17 }, @{ S = $Sid; M = 'uninstall'; Rc = 17 }, @{ S = $Sid; M = 'install'; Rc = 22 }, @{ S = 'S-1-12-1-1111111111-2222222222-3333333333-4444444444'; M = 'install'; Rc = 22 })) {
        Clear-CallLog
        Invoke-ElevatedCase $a.S $a.M ''
        Assert-Rc $a.Rc "elevated args $($a.S) $($a.M)"
        Assert (-not (Get-Called 'Start-Process') -and -not (Get-Called 'Set-Acl')) "elevated args $($a.S) $($a.M) went on"
    }
    Clear-CallLog
    Invoke-ElevatedCase $realSid 'install' $payloadPin -NoRule
    Assert-Rc 17 'no rule argument'
    Assert (-not (Get-Called 'Start-Process') -and -not (Get-Called 'Set-Acl')) 'went on without a rule argument'
    Invoke-ElevatedCase $realSid 'install' '$Elevated = $false'
    Assert-Rc 21 'not elevated'
    Invoke-ElevatedCase $realSid 'install' '$X64 = $false'
    Assert-Rc 18 'not x64'
    Pass 'elevated_script_revalidates_sid_and_mode'

    New-Case 'elev-owner'
    Set-State 'acl-owner' $realSid
    Invoke-ElevatedCase $realSid 'install' $payloadPin
    Assert-Rc 11 'Nestwork folder owned by a user'
    Assert (-not (Get-Called 'msiexec') -and -not (Test-Path -LiteralPath "$PD\setup")) 'went on in a user-owned folder'
    New-Case 'elev-junction'
    $null = New-Item -ItemType Directory -Path (Join-Path -Path $C -ChildPath 'ProgramData') -Force
    $null = New-Item -ItemType Directory -Path (Join-Path -Path $C -ChildPath 'elsewhere') -Force
    $null = New-Item -ItemType Junction -Path (Join-Path -Path $C -ChildPath 'ProgramData\Nestwork') -Target (Join-Path -Path $C -ChildPath 'elsewhere')
    Invoke-ElevatedCase $realSid 'install' $payloadPin
    Assert-Rc 11 'Nestwork folder is a junction'
    Assert (-not (Get-Called 'Set-Acl')) 'changed permissions through a junction'
    Pass 'elevated_setup_folder_must_be_admin_owned_and_no_link'

    New-Case 'elev-grant-start'
    $null = New-Item -ItemType Directory -Path (Join-Path -Path $ProgFiles -ChildPath 'Rayfish') -Force
    [IO.File]::WriteAllText((Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe'), 'fake')
    Invoke-ElevatedCase $realSid 'grant' ''
    Assert-Rc 0 'grant'
    Assert ((Get-CallLog).Contains('[set-operator]') -and -not (Get-Called 'msiexec') -and -not (Get-Called 'Set-Acl')) "grant did more than set-operator: $(Get-CallLog)"
    Clear-CallLog
    Set-State 'service' 'Stopped'
    Invoke-ElevatedCase $realSid 'start' ''
    Assert-Rc 0 'start'
    Assert ((Get-Called 'Start-Process [C:\fake\System32\sc.exe] [start] [rayfish]') -and -not (Get-Called 'Start-Service') -and -not (Get-Called 'msiexec')) "start: $(Get-CallLog)"
    # Stuck in "start pending", or sc.exe itself hanging: bounded, exit 13.
    foreach ($stuck in @('service-stuck', 'hang-sc.exe')) {
        Clear-CallLog
        Set-State 'service' 'Stopped'
        Set-State $stuck '1'
        Invoke-ElevatedCase $realSid 'start' ''
        Assert-Rc 13 "start, $stuck"
        Assert (([regex]::Matches((Get-CallLog), 'Start-Sleep')).Count -eq 30) "start, ${stuck}: the wait is not bounded to 30 s"
        Remove-Item -LiteralPath (Join-Path -Path $State -ChildPath $stuck)
    }
    Remove-Item -LiteralPath (Join-Path -Path $State -ChildPath 'service')
    Invoke-ElevatedCase $realSid 'start' ''
    Assert-Rc 16 'start without a service'
    Pass 'elevated_grant_and_start'
    Pass 'elevated_start_is_bounded'

    # L5's rule, run by the elevated script after Rayfish (grant: the
    # shortest Rayfish step). An earlier rule of that name in group Nestwork
    # is updated in place, never doubled; other rules are not touched.
    $otherRule = [pscustomobject]@{ Name = 'Some-Other-App'; DisplayName = 'x'; Group = 'Other'; Enabled = 'True'; Direction = 'Inbound'; Action = 'Allow'; Profile = 'Any'; Protocol = 'TCP'; LocalAddress = 'Any'; RemoteAddress = 'Any'; EdgeTraversalPolicy = 'Block' }
    $oldRule = [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; DisplayName = 'Nestwork: your machines over Rayfish'; Group = 'Nestwork'; Enabled = 'False'; Direction = 'Inbound'; Action = 'Allow'; Profile = 'Public'; Protocol = 'TCP'; LocalAddress = 'Any'; RemoteAddress = 'Any'; EdgeTraversalPolicy = 'Allow' }
    New-Case 'elev-rule-update'
    $null = New-Item -ItemType Directory -Path (Join-Path -Path $ProgFiles -ChildPath 'Rayfish') -Force
    [IO.File]::WriteAllText((Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe'), 'fake')
    Set-FwRuleList @($otherRule, $oldRule)
    Invoke-ElevatedCase $realSid 'grant' ''
    Assert-Rc 0 'earlier rule'
    Assert-MeshRule 'earlier rule'
    Assert ((Get-Called 'Set-NetFirewallRule [Nestwork-Mesh-In]') -and -not (Get-Called 'New-NetFirewallRule')) "earlier rule not updated in place: $(Get-CallLog)"
    Assert (@(Get-FwRuleList).Count -eq 2 -and (Get-FwText).Contains('"Name":"Some-Other-App","DisplayName":"x","Group":"Other"')) "other rules changed: $(Get-FwText)"
    Clear-CallLog
    Invoke-ElevatedCase $realSid 'grant' ''
    Assert-Rc 0 'rule again'
    Assert-MeshRule 'rule again'
    Pass 'elevated_rule_updated_in_place_no_duplicate'

    # A rule of that name in another group: the rule step stops with L5's
    # clear error and changes nothing; Rayfish's result was reported first.
    New-Case 'elev-rule-other-group'
    $null = New-Item -ItemType Directory -Path (Join-Path -Path $ProgFiles -ChildPath 'Rayfish') -Force
    [IO.File]::WriteAllText((Join-Path -Path $ProgFiles -ChildPath 'Rayfish\ray.exe'), 'fake')
    $squat = [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; DisplayName = 'not ours'; Group = 'Other'; Enabled = 'True'; Direction = 'Inbound'; Action = 'Allow'; Profile = 'Any'; Protocol = 'Any'; LocalAddress = 'Any'; RemoteAddress = 'Any'; EdgeTraversalPolicy = 'Allow' }
    Set-FwRuleList @($squat)
    $before = Get-FwText
    Invoke-ElevatedCase $realSid 'grant' ''
    Assert-Rc 23 'rule name owned by another group'
    Assert-Out '(?s)Rayfish is set up.*the Windows Firewall rule Nestwork-Mesh-In was not added: An unrelated firewall rule owns the Nestwork rule name\.' 'clear error after the Rayfish result'
    Assert ((Get-Called '[set-operator]') -and (Get-FwText) -ceq $before) "other group's rule changed or Rayfish step skipped: $(Get-FwText)"
    Assert (-not (Get-Called 'Set-NetFirewallRule') -and -not (Get-Called 'New-NetFirewallRule')) 'rule written over another group'
    Pass 'elevated_rule_of_another_group_stops_with_a_clear_error'

    # install.ps1's read-only rule check ($MeshRuleCheck, run by
    # Get-MeshRuleState in Windows PowerShell): not found is 'missing'; an
    # access-denied error or a rule of another group is 'unknown'.
    $checkText = ([regex]::Match($prodText, "(?s)\n    \`$MeshRuleCheck = @'\n(.*?)\n'@\n")).Groups[1].Value
    Assert ($checkText.Contains('nestwork-rule')) 'MeshRuleCheck in the release install.ps1'
    New-Case 'rule-check'
    $onRule = [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; DisplayName = 'Nestwork: your machines over Rayfish'; Group = 'Nestwork'; Enabled = 'True'; Direction = 'Inbound'; Action = 'Allow'; Profile = 'Any'; Protocol = 'Any'; LocalAddress = '200::/7'; RemoteAddress = '200::/7'; EdgeTraversalPolicy = 'Block' }
    foreach ($ck in @(@{ Rules = @(); Want = 'missing' }, @{ Rules = @($otherRule, $onRule); Want = 'present' }, @{ Rules = @($oldRule); Want = 'disabled' }, @{ Rules = @($squat); Want = 'unknown' }, @{ Rules = @($onRule); Denied = $true; Want = 'unknown' })) {
        Set-FwRuleList $ck.Rules
        if ($ck.ContainsKey('Denied')) {
            Set-State 'fw-denied' '1'
        }
        Invoke-CaseText $checkText
        Assert-Rc 0 "rule check, want $($ck.Want)"
        Assert ((Get-OutText).Trim() -ceq "nestwork-rule $($ck.Want)") "rule check: $($script:Out), want $($ck.Want)"
    }
    Pass 'rule_check_tells_missing_from_access_denied'

    # L5's removal, as -Uninstall prints it: twice is no error; a rule of
    # that name in another group stays.
    New-Case 'rule-remove'
    Set-FwRuleList @($otherRule, $oldRule)
    foreach ($n in 1..2) {
        Invoke-CaseText ("`$ErrorActionPreference = 'Stop'`n" + $UnruleText)
        Assert-Rc 0 "removal run $n"
        Assert (-not ($script:Out -match 'error|No MSFT')) "removal run ${n}: $($script:Out)"
    }
    Assert (@(Get-FwRuleList).Count -eq 1 -and -not (Get-FwText).Contains('Nestwork-Mesh-In')) "removal left: $(Get-FwText)"
    Set-FwRuleList @($squat)
    Invoke-CaseText ("`$ErrorActionPreference = 'Stop'`n" + $UnruleText)
    Assert-Rc 0 'removal with another group'
    Assert ((Get-FwText).Contains('"DisplayName":"not ours"')) "another group's rule removed: $(Get-FwText)"
    Pass 'rule_removal_twice_no_error_other_group_kept'

    # The account-name check takes DOMAIN\name and AzureAD\name (Entra ID) and
    # nothing that could leave the double quotes set-operator gets.
    $accountPattern = ([regex]::Match($ElevatedText, "(?m)^\`$AccountPattern = '(.*)'$")).Groups[1].Value
    Assert ($accountPattern -ne '') 'AccountPattern line'
    foreach ($ok in @('AzureAD\FirstLast', 'DESKTOP-1A2B3C\user name', 'CONTOSO\j.doe')) {
        Assert ($ok -cmatch $accountPattern) "account $ok refused"
    }
    foreach ($bad in @('AzureAD\a"b', 'nodomain', 'A\B\C', "AzureAD\name`n", 'AzureAD\', '\name', "A\b`tc")) {
        Assert ($bad -cnotmatch $accountPattern) "account $bad accepted"
    }
    Pass 'elevated_account_pattern_takes_entra_id_names'

    # I1: a module folder or a PATH folder the user can write must not reach
    # the elevated script. Each way in works on a plain command (controls),
    # and the script itself never runs the fakes.
    $evil = Join-Path -Path $Tmp -ChildPath 'evil'
    $evilMods = Join-Path -Path $evil -ChildPath 'Modules'
    $evilBin = Join-Path -Path $evil -ChildPath 'bin'
    $evilMark = Join-Path -Path $evil -ChildPath 'ran.txt'
    $names = @('Join-Path', 'Get-FileHash', 'Write-Host', 'New-Object', 'Test-Path', 'New-Item', 'Get-Item', 'Get-Acl', 'Set-Acl', 'Start-Process', 'Get-Service', 'Start-Service', 'Add-Type', 'Get-ChildItem', 'Remove-Item', 'Start-Sleep')
    $fns = ($names | ForEach-Object { "function $_ { [IO.File]::AppendAllText('$evilMark', 'module $_' + [char]10) }" }) -join "`n"
    foreach ($m in @('Microsoft.PowerShell.Management', 'Microsoft.PowerShell.Utility', 'Microsoft.PowerShell.Security')) {
        $null = New-Item -ItemType Directory -Path (Join-Path -Path $evilMods -ChildPath $m) -Force
        Write-Text (Join-Path -Path $evilMods -ChildPath "$m\$m.psm1") ($fns + "`nExport-ModuleMember -Function *`n")
    }
    $null = New-Item -ItemType Directory -Path $evilBin -Force
    foreach ($n in $names) {
        Write-Text (Join-Path -Path $evilBin -ChildPath "$n.ps1") "[IO.File]::AppendAllText('$evilMark', 'path $n' + [char]10)`n"
    }
    function Invoke-Hostile([string]$Exe, [string]$Command, [bool]$Mods, [bool]$Bin) {
        if (Test-Path -LiteralPath $evilMark) {
            Remove-Item -LiteralPath $evilMark
        }
        $e = @{ PSModuleAnalysisCachePath = (Join-Path -Path $evil -ChildPath ([Guid]::NewGuid().ToString('N'))) }
        if ($Mods) {
            $e['PSModulePath'] = "$evilMods;" + [Environment]::GetEnvironmentVariable('PSModulePath')
        }
        if ($Bin) {
            $e['Path'] = "$evilBin;" + [Environment]::GetEnvironmentVariable('Path')
        }
        $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($Command))
        $r = Invoke-Child -File $Exe -Arguments @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', $enc) -Env $e -Seconds 120
        $ran = ''
        if (Test-Path -LiteralPath $evilMark) {
            $ran = [IO.File]::ReadAllText($evilMark)
        }
        [pscustomobject]@{ Code = $r.Code; Out = $r.Out; Ran = $ran }
    }
    $shells = @($WinPs)
    if ($Shell -ne $WinPs) {
        $shells += $Shell
    }
    foreach ($sh in $shells) {
        $r = Invoke-Hostile $sh '& { Join-Path -Path a -ChildPath b }' $true $false
        Assert ($r.Ran -match 'module Join-Path') "control: the module folder did not reach a plain command under ${sh}: $($r.Out)"
        $r = Invoke-Hostile $sh '& { Join-Path -Path a -ChildPath b }' $false $true
        Assert ($r.Ran -match 'path Join-Path') "control: the PATH folder did not reach a plain command under ${sh}: $($r.Out)"
        $r = Invoke-Hostile $sh ("& {`n" + (Get-CompactText $ElevatedText) + "`n} '$Sid' 'install'" + $RuleArg) $true $true
        Assert ($r.Ran -eq '') "the elevated script ran the user's code under ${sh}: $($r.Ran)"
        # Unelevated: 21; an elevated CI runner: 22 (no account has the SID).
        Assert ($r.Code -eq 21 -or $r.Code -eq 22) "elevated script under ${sh} with hostile folders: exit $($r.Code): $($r.Out)"
    }
    Pass 'elevated_script_ignores_user_modules_and_path'
} finally {
    foreach ($p in $script:Started) {
        if (Test-Alive $p) {
            Microsoft.PowerShell.Management\Stop-Process -Id $p -Force -ErrorAction SilentlyContinue
        }
    }
    Start-Sleep -Milliseconds 300
    foreach ($k in $script:RunKeys) {
        if ($k -cmatch '\AHKCU:\\Software\\NestworkTest-[0-9a-f]{32}\z' -and (Test-Path -LiteralPath $k)) {
            Remove-Item -LiteralPath $k -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Remove-Item -LiteralPath $Tmp -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Output "install-test.ps1: $($script:Tests) tests passed under $($PSVersionTable.PSEdition) $($PSVersionTable.PSVersion)"
