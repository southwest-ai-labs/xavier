#!/usr/bin/env pwsh
# Xavier backup script.
# Creates a dated backup using `xavier backup create` (SQLite Online Backup API)
# plus optional project memory/ and config/ directories.

param(
    [string]$BackupRoot = $(if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        Join-Path $env:LOCALAPPDATA (Join-Path 'xavier' 'backups')
    } else {
        Join-Path $HOME (Join-Path 'xavier' 'backups')
    }),
    [int]$RetentionDays = 30,
    [string]$XavierBin = ''
)

$ErrorActionPreference = 'Stop'

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$ProjectRoot = (Resolve-Path (Join-Path $ScriptDir '..')).Path
$DateStamp = Get-Date -Format 'yyyy-MM-dd'
$BackupRootPath = [System.IO.Path]::GetFullPath($BackupRoot)
$Destination = Join-Path $BackupRootPath $DateStamp

function Write-Info {
    param([string]$Message)
    Write-Host "[$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] $Message"
}

function Resolve-XavierBinary {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (Test-Path -LiteralPath $ExplicitPath -PathType Leaf) {
            return (Resolve-Path -LiteralPath $ExplicitPath).Path
        }
        throw "Xavier binary not found at '$ExplicitPath'. Pass a valid binary path via -XavierBin <path> or add 'xavier' to your PATH."
    }

    $cmd = Get-Command 'xavier' -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }

    throw "Could not find 'xavier' on PATH. Pass the binary path via -XavierBin <path-to-xavier> (for example: .\scripts\backup.ps1 -XavierBin 'C:\path\to\xavier.exe') or add the directory containing 'xavier' to your PATH."
}

function Copy-DirectoryIfExists {
    param(
        [string]$Name,
        [string]$TargetRoot
    )

    $source = Join-Path $ProjectRoot $Name
    if (-not (Test-Path -LiteralPath $source -PathType Container)) {
        Write-Info "Skipping missing directory: $Name"
        return
    }

    $target = Join-Path $TargetRoot $Name
    if (Test-Path -LiteralPath $target) {
        Remove-Item -LiteralPath $target -Recurse -Force
    }
    Copy-Item -LiteralPath $source -Destination $TargetRoot -Recurse -Force
    Write-Info "Copied directory: $Name"
}

$XavierPath = Resolve-XavierBinary -ExplicitPath $XavierBin

New-Item -ItemType Directory -Path $Destination -Force | Out-Null
Write-Info "Backup destination: $Destination"

$UtcStamp = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
$SnapshotOut = Join-Path $Destination "xavier-$UtcStamp"
Write-Info "Running online backup via: $XavierPath backup create --out $SnapshotOut"
& $XavierPath backup create --out $SnapshotOut
if ($LASTEXITCODE -ne 0) {
    throw "xavier backup create failed with exit code $LASTEXITCODE"
}

Copy-DirectoryIfExists -Name 'memory' -TargetRoot $Destination
Copy-DirectoryIfExists -Name 'config' -TargetRoot $Destination

$cutoff = (Get-Date).AddDays(-$RetentionDays)
Get-ChildItem -Path $BackupRootPath -Directory -ErrorAction SilentlyContinue |
    Where-Object {
        $_.Name -match '^\d{4}-\d{2}-\d{2}$' -and
        $_.LastWriteTime -lt $cutoff
    } |
    ForEach-Object {
        Write-Info "Removing expired backup: $($_.FullName)"
        Remove-Item -LiteralPath $_.FullName -Recurse -Force
    }

Write-Info "Backup completed."
