# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Tests what the Windows installer (crates/server/src/api/install/install.ps1)
# does about the OpenSSH client. It installs nothing: it takes the functions out
# of the script and replaces the command that adds the feature to Windows.
#
#   powershell -File scripts/test-install-ps1.ps1   (Windows PowerShell 5.1)
#   pwsh -File scripts/test-install-ps1.ps1
$ErrorActionPreference = 'Stop'

$installer = Join-Path $PSScriptRoot '../crates/server/src/api/install/install.ps1'
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $installer).Path, [ref]$null, [ref]$errors)
if ($errors) { throw "install.ps1 does not parse: $($errors[0])" }
$ast.FindAll({ $args[0] -is [Management.Automation.Language.FunctionDefinitionAst] }, $false) |
    ForEach-Object { . ([scriptblock]::Create($_.Extent.Text)) }

$work = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
$first = Join-Path $work 'first'
$second = Join-Path $work 'second'
$script:failed = 0

function Reset-Folders([string[]]$WithClient) {
    if (Test-Path $work) { Remove-Item -Recurse -Force $work }
    New-Item -ItemType Directory -Path $first, $second | Out-Null
    $WithClient | Where-Object { $_ } | ForEach-Object { New-Item -ItemType File -Path (Join-Path $_ 'ssh.exe') | Out-Null }
    $script:added = 0
}

function Assert-Match([string]$What, [string]$Text, [string]$Pattern) {
    if ($Text -match $Pattern) { Write-Host "ok      $What"; return }
    Write-Host "NOT OK  $What`n        '$Text' does not match '$Pattern'"
    $script:failed++
}

# Everything the check prints, whichever stream it goes to.
function Get-Report([switch]$Install) {
    (Confirm-OpenSSH -Install:$Install -Folders $first, $second *>&1 | Out-String) -replace '\s+', ' '
}

try {
    # A function in place of the program prints what the program would.
    function Show-Banner { $script:banner }
    foreach ($case in @(
            @('OpenSSH_for_Windows_9.5p1, LibreSSL 3.8.2', '9.5'),
            @('OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2', '8.1'),
            @('OpenSSH_10.0p2 Debian-7, OpenSSL 3.5.1', '10.0'),
            @('no version here', ''))) {
        $script:banner = $case[0]
        Assert-Match "the version of $($case[0])" "$(Get-OpenSSHVersion 'Show-Banner')" "^$([regex]::Escape($case[1]))$"
    }
    # The real one prints it to standard error.
    if ($env:OS -eq 'Windows_NT') {
        $real = Join-Path $env:SystemRoot 'System32\OpenSSH\ssh.exe'
        Assert-Match "the version of $real" "$(Get-OpenSSHVersion $real)" '^\d+\.\d+$'
    }

    # From here on the clients are empty files, so their version is set.
    function Get-OpenSSHVersion([string]$Ssh) { $script:version }
    function Add-WindowsCapability([switch]$Online, [string]$Name) {
        $script:added++
        New-Item -ItemType File -Path (Join-Path $second 'ssh.exe')
    }

    $script:version = [version]'9.5'
    Reset-Folders $second
    Assert-Match 'a new enough client is reported' (Get-Report) '==> Found OpenSSH 9\.5'

    $script:version = [version]'8.9'
    Assert-Match '8.9 is new enough' (Get-Report) '==> Found OpenSSH 8\.9'

    $script:version = [version]'10.0'
    Assert-Match '10.0 is newer than 8.9' (Get-Report) '==> Found OpenSSH 10\.0'

    $script:version = [version]'8.1'
    Reset-Folders $first, $second
    Assert-Match 'an old client is named with its version' (Get-Report) 'first.ssh\.exe is OpenSSH 8\.1\. .*need 8\.9 or later'
    Assert-Match 'an old client is not replaced' (Get-Report -Install) 'is OpenSSH 8\.1'
    Assert-Match 'nothing was added to Windows' "$script:added" '^0$'

    $script:version = $null
    Assert-Match 'a client without a version is reported' (Get-Report) 'cannot tell the version of .*8\.9 or later'

    $script:version = [version]'9.5'
    Reset-Folders @()
    Assert-Match 'a missing client is reported' (Get-Report) 'no OpenSSH client.*-InstallOpenSSH'
    Assert-Match 'it is not added unasked' "$script:added" '^0$'
    Assert-Match 'it is added when asked' (Get-Report -Install) 'Adding the OpenSSH client.*Found OpenSSH 9\.5'
    Assert-Match 'it is added once' "$script:added" '^1$'

    function Add-WindowsCapability([switch]$Online, [string]$Name) { $script:added++ }
    Reset-Folders @()
    Assert-Match 'a client that is still missing afterwards is reported' (Get-Report -Install) 'no OpenSSH client'

    # As on Windows Server 2016, which has no such feature.
    function Add-WindowsCapability([switch]$Online, [string]$Name) { throw 'feature name unknown' }
    Assert-Match 'the installation goes on when Windows cannot add it' (Get-Report -Install) 'could not add it: feature name unknown.*no OpenSSH client'
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($script:failed) { throw "$script:failed checks failed" }
