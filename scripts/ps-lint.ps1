# Lints PowerShell files with PSScriptAnalyzer 1.24.0 and fails on any
# finding (every default rule, every severity) or parse error. The module is
# downloaded from the PowerShell Gallery into a temp folder and checked
# against the SHA-256 below before it loads; nothing is installed.
#
#   pwsh -NoProfile -File scripts/ps-lint.ps1 <file>...
#
# Files need not end in .ps1 (scripts/install.ps1.in is read as text).
# Used by .github/workflows/ci.yml (windows job) and release.yml.
param(
    [Parameter(Mandatory = $true, ValueFromRemainingArguments = $true)]
    [string[]]$Path
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Version = '1.24.0'
$Sha256 = 'e86c97d44bb1bc8a1de35e753b85ea1d938f6f9f881639a181507e079bca4556'
$Url = "https://www.powershellgallery.com/api/v2/package/PSScriptAnalyzer/$Version"

if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}
$dir = Join-Path -Path ([IO.Path]::GetTempPath()) -ChildPath ('nestwork-pssa-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $dir
$failed = 0
try {
    $zip = Join-Path -Path $dir -ChildPath 'pssa.zip'
    Invoke-WebRequest -Uri $Url -OutFile $zip -UseBasicParsing -TimeoutSec 120
    $sum = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($sum -cne $Sha256) {
        throw "PSScriptAnalyzer $Version from $Url has SHA-256 $sum, not the pinned $Sha256"
    }
    $module = Join-Path -Path $dir -ChildPath 'PSScriptAnalyzer'
    Expand-Archive -LiteralPath $zip -DestinationPath $module
    Import-Module -Name (Join-Path -Path $module -ChildPath 'PSScriptAnalyzer.psd1') -Force

    foreach ($p in $Path) {
        $full = (Resolve-Path -LiteralPath $p).ProviderPath
        $tokens = $null
        $errors = $null
        $null = [Management.Automation.Language.Parser]::ParseFile($full, [ref]$tokens, [ref]$errors)
        foreach ($e in @($errors)) {
            Write-Output "${p}:$($e.Extent.StartLineNumber): parse error: $($e.Message)"
            $failed++
        }
        $text = [IO.File]::ReadAllText($full)
        foreach ($r in @(Invoke-ScriptAnalyzer -ScriptDefinition $text)) {
            Write-Output "${p}:$($r.Line): $($r.Severity) $($r.RuleName): $($r.Message)"
            $failed++
        }
        Write-Output "checked $p"
    }
} finally {
    # The loaded module's DLLs stay locked until this process ends.
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed -gt 0) {
    Write-Output "ps-lint.ps1: $failed finding(s)"
    exit 1
}
Write-Output "ps-lint.ps1: PSScriptAnalyzer $Version found nothing"
