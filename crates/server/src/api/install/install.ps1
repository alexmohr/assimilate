# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Installs the Assimilate agent on this Windows host and enrolls it.
#
#   & ([scriptblock]::Create((irm https://SERVER/install.ps1))) `
#     -Server https://SERVER -Token enr_... -ServerKey KEY
#
# Run it from an administrator PowerShell. The enrollment token is single-use
# and short-lived; it is traded, over a channel only a server holding the key
# can complete, for the agent's own token.
#
# borg reaches a repository on an SSH host through Windows' OpenSSH client.
# The script says when that is missing or too old; with -InstallOpenSSH it
# adds the client when Windows has none.
param(
    [Parameter(Mandatory = $true)][string]$Server,
    [Parameter(Mandatory = $true)][string]$Token,
    [Parameter(Mandatory = $true)][string]$ServerKey,
    [switch]$SkipService,
    [switch]$InstallOpenSSH,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$Version = '@VERSION@'
$ReleasesUrl = if ($env:ASSIMILATE_RELEASES_URL) { $env:ASSIMILATE_RELEASES_URL } else { 'https://github.com/alexmohr/assimilate/releases/download' }
$InstallDir = Join-Path $env:ProgramFiles 'Assimilate'
$Server = $Server.TrimEnd('/')
if ($Server -like 'http://*') { Write-Warning "$Server is not HTTPS, so the downloads cannot be trusted" }

function Fail([string]$Message) {
    Write-Error "install.ps1: $Message"
    exit 1
}

# The client the agent will use: the first of the two places it looks in.
function Find-OpenSSH([string[]]$Folders) {
    $Folders | ForEach-Object { Join-Path $_ 'ssh.exe' } | Where-Object { Test-Path $_ -PathType Leaf } | Select-Object -First 1
}

# What `ssh -V` prints, such as "OpenSSH_for_Windows_9.5p1, LibreSSL 3.8.2".
# It goes to standard error, which must not stop the script.
function Get-OpenSSHVersion([string]$Ssh) {
    $ErrorActionPreference = 'Continue'
    $banner = (& $Ssh -V 2>&1 | Out-String)
    if ($banner -match 'OpenSSH_(?:for_Windows_)?(\d+)\.(\d+)') { [version]"$($Matches[1]).$($Matches[2])" }
}

# The server signs a login only for a client that says which host it is for,
# which OpenSSH does since 8.9.
function Confirm-OpenSSH([string[]]$Folders, [switch]$Install) {
    $docs = 'https://alexmohr.github.io/assimilate/docs/windows/#openssh'
    $ssh = Find-OpenSSH $Folders
    if (-not $ssh -and $Install) {
        Write-Host '==> Adding the OpenSSH client of Windows'
        try {
            Add-WindowsCapability -Online -Name 'OpenSSH.Client~~~~0.0.1.0' | Out-Null
        } catch {
            Write-Warning "Windows could not add it: $_"
        }
        $ssh = Find-OpenSSH $Folders
    }
    if (-not $ssh) {
        Write-Warning "this host has no OpenSSH client, so it cannot back up to a repository on an SSH host. Run this script with -InstallOpenSSH to add it, or see $docs"
        return
    }
    $found = Get-OpenSSHVersion $ssh
    if (-not $found) {
        Write-Warning "cannot tell the version of $ssh. Backups to a repository on an SSH host need OpenSSH 8.9 or later, see $docs"
    } elseif ($found -lt [version]'8.9') {
        Write-Warning "$ssh is OpenSSH $found. Backups to a repository on an SSH host need 8.9 or later, see $docs"
    } else {
        Write-Host "==> Found OpenSSH $found"
    }
}

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Fail 'run this from an administrator PowerShell'
}
if ($Version -eq ('@' + 'VERSION@')) { Fail 'this script was not served by an Assimilate server' }
if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { Fail "unsupported architecture: $env:PROCESSOR_ARCHITECTURE" }
$service = Get-Service -Name 'assimilate-agent' -ErrorAction SilentlyContinue
if ($service -and -not $Force) {
    Fail 'this host already has the assimilate-agent service; use -Force to install again'
}
$wasRunning = $service -and $service.Status -eq 'Running'

# Starts the service that was stopped to replace the agent, unless
# `service install` does. It goes on with the token it had.
function Resume-Agent {
    if ($wasRunning) { Start-Service -Name 'assimilate-agent' -ErrorAction Continue }
}

$name = "assimilate-agent-$Version-x86_64-pc-windows-msvc.zip"
$base = "$ReleasesUrl/v$Version"
$work = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
New-Item -ItemType Directory -Path $work | Out-Null
try {
    Write-Host "==> Downloading $name"
    Invoke-WebRequest "$base/$name" -OutFile (Join-Path $work $name) -UseBasicParsing
    Invoke-WebRequest "$base/SHA256SUMS" -OutFile (Join-Path $work 'SHA256SUMS') -UseBasicParsing
    $line = Get-Content (Join-Path $work 'SHA256SUMS') | Where-Object { $_ -match " \*?$([regex]::Escape($name))$" } | Select-Object -First 1
    if (-not $line) { Fail "SHA256SUMS does not list $name" }
    $expected = ($line -split '\s+')[0]
    $actual = (Get-FileHash (Join-Path $work $name) -Algorithm SHA256).Hash
    if ($actual -ne $expected.ToUpperInvariant()) { Fail "the SHA-256 of $name is $actual, expected $expected" }
    Write-Host '==> SHA-256 verified'

    # Windows does not let the program of a running service be overwritten.
    if ($wasRunning) {
        Write-Host '==> Stopping the service to replace the agent'
        $service | Stop-Service
    }
    try {
        Expand-Archive (Join-Path $work $name) -DestinationPath $InstallDir -Force
    } catch {
        Resume-Agent
        throw
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

# Before the service starts: the agent looks for the client only then.
Confirm-OpenSSH -Install:$InstallOpenSSH -Folders (Join-Path $env:ProgramFiles 'OpenSSH'), (Join-Path $env:SystemRoot 'System32\OpenSSH')

$agent = Join-Path $InstallDir 'assimilate-agent\assimilate-agent.exe'
Write-Host "==> Enrolling this host with $Server"
$env:BORG_ENROLLMENT_TOKEN = $Token
try {
    $agentToken = (& $agent --enroll --server-url $Server --server-key $ServerKey | Select-Object -First 1)
    if ($LASTEXITCODE -ne 0 -or -not $agentToken) {
        Resume-Agent
        Fail 'enrollment failed; create a new token in the Add agent dialog and try again'
    }
} finally {
    Remove-Item Env:\BORG_ENROLLMENT_TOKEN -ErrorAction SilentlyContinue
}

if ($SkipService) {
    Write-Host '==> Skipping the service; the agent token was not stored'
    Resume-Agent
    exit 0
}
$env:BORG_SERVER_URL = $Server
$env:BORG_SERVER_KEY = $ServerKey
$env:BORG_AGENT_TOKEN = $agentToken
try {
    & $agent service install
    if ($LASTEXITCODE -ne 0) {
        Resume-Agent
        Fail 'installing the service failed'
    }
} finally {
    Remove-Item Env:\BORG_SERVER_URL, Env:\BORG_SERVER_KEY, Env:\BORG_AGENT_TOKEN -ErrorAction SilentlyContinue
}
Write-Host '==> The agent is running as a Windows service and starts at boot'
