# Xavier Installer Build Script
# This script builds the Windows installers (MSI and Inno Setup EXE) for Xavier.
# It fails closed: a missing/empty binary or a missing panel build aborts the
# build instead of shipping a placeholder into the artifact (issue #4242).

param(
    [string]$Version = "",
    [string]$TargetTriple = "x86_64-pc-windows-msvc"
)

$ErrorActionPreference = "Stop"
$PSScriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
Set-Location $PSScriptRoot

function Fail-Build([string]$Message) {
    Write-Host "FATAL: $Message" -ForegroundColor Red
    exit 1
}

if (-not $Version) {
    $CargoToml = Join-Path (Split-Path -Parent $PSScriptRoot) "Cargo.toml"
    if (Test-Path -LiteralPath $CargoToml) {
        $VersionLine = Select-String -Path $CargoToml -Pattern '^version = "(.+)"$' | Select-Object -First 1
        if ($VersionLine) { $Version = $VersionLine.Matches[0].Groups[1].Value }
    }
    if (-not $Version) { Fail-Build "Could not determine version from Cargo.toml; pass -Version explicitly." }
}

Write-Host "--- Xavier Installer Build ($Version) ---" -ForegroundColor Cyan

# Ensure output directory dist exists in root
$DistDir = Join-Path $PSScriptRoot "..\dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

# 1. Check for binaries in target-triple or target release
$TargetReleaseDir = "..\target\$TargetTriple\release"
$DefaultReleaseDir = "..\target\release"

New-Item -ItemType Directory -Force -Path $DefaultReleaseDir | Out-Null

if (Test-Path "$TargetReleaseDir\xavier.exe") {
    Copy-Item "$TargetReleaseDir\xavier.exe" "$DefaultReleaseDir\xavier.exe" -Force
}
if (Test-Path "$TargetReleaseDir\xavier-tui.exe") {
    Copy-Item "$TargetReleaseDir\xavier-tui.exe" "$DefaultReleaseDir\xavier-tui.exe" -Force
}

if (-not (Test-Path "$DefaultReleaseDir\xavier.exe")) {
    Write-Warning "xavier.exe not found in $DefaultReleaseDir or $TargetReleaseDir. Building now..."
    Push-Location ..
    try {
        cargo build --locked --release --target $TargetTriple --features "release-safe,pageindex-pdfium,cli-interactive" --bin xavier --bin xavier-tui
        if ($LASTEXITCODE -ne 0) {
            Fail-Build "cargo build --release --target $TargetTriple --features release-safe,pageindex-pdfium,cli-interactive failed with exit code $LASTEXITCODE."
        }
    } finally {
        Pop-Location
    }
    if (Test-Path "$TargetReleaseDir\xavier.exe") {
        Copy-Item "$TargetReleaseDir\xavier.exe" "$DefaultReleaseDir\xavier.exe" -Force
    }
}

# Fail closed on missing or empty binaries. An empty xavier-tui.exe used to be
# fabricated here and then packaged by xavier.wxs (Start Menu shortcut) and by
# setup.iss (FileExists check), so the installer looked fine and shipped broken.
$RequiredBinaries = @("xavier.exe", "xavier-tui.exe")
foreach ($Binary in $RequiredBinaries) {
    $BinaryPath = Join-Path $DefaultReleaseDir $Binary
    if (-not (Test-Path -LiteralPath $BinaryPath)) {
        Fail-Build "$Binary is missing from $DefaultReleaseDir and $TargetReleaseDir. Build it before packaging: cargo build --release --target $TargetTriple --bin xavier --bin xavier-tui"
    }
    if ((Get-Item -LiteralPath $BinaryPath).Length -eq 0) {
        Fail-Build "$Binary is 0 bytes at $BinaryPath. Delete it and rebuild: cargo build --release --target $TargetTriple --bin xavier --bin xavier-tui"
    }
}

if (-not (Test-Path "..\config\xavier.config.json")) {
    New-Item -ItemType Directory -Force -Path "..\config" | Out-Null
    Set-Content -Path "..\config\xavier.config.json" -Value "{}"
}

# 2. Check for Panel UI
if (-not (Test-Path "..\panel-ui\build\index.html")) {
    Write-Warning "Panel UI build not found. Attempting to build..."
    Push-Location ..\panel-ui
    try {
        pnpm install
        if ($LASTEXITCODE -ne 0) { Fail-Build "pnpm install failed in panel-ui (exit code $LASTEXITCODE)." }
        pnpm build
        if ($LASTEXITCODE -ne 0) { Fail-Build "pnpm build failed in panel-ui (exit code $LASTEXITCODE)." }
    } finally {
        Pop-Location
    }
}

# A placeholder panel must never reach the .msi: heat.exe harvests this
# directory, so an empty or stub index.html ships as "the web UI".
$PanelIndex = "..\panel-ui\build\index.html"
if (-not (Test-Path -LiteralPath $PanelIndex)) {
    Fail-Build "panel-ui/build/index.html is missing. Build the UI before packaging: pnpm --prefix panel-ui install; pnpm --prefix panel-ui build"
}
if ((Get-Item -LiteralPath $PanelIndex).Length -eq 0) {
    Fail-Build "panel-ui/build/index.html is 0 bytes. Rebuild the UI: pnpm --prefix panel-ui build"
}
if ((Get-Content -LiteralPath $PanelIndex -Raw) -match "Xavier Panel UI Placeholder") {
    Fail-Build "panel-ui/build/index.html is the placeholder written by an older build-installer.ps1. Delete panel-ui/build and rebuild the real UI: pnpm --prefix panel-ui build"
}

# 3. Detect Installer Tools
$WiXFound = Get-Command candle.exe -ErrorAction SilentlyContinue
$InnoFound = Get-Command iscc.exe -ErrorAction SilentlyContinue
$HeatFound = Get-Command heat.exe -ErrorAction SilentlyContinue

if (-not $WiXFound -and -not $InnoFound) {
    Write-Error "Neither WiX Toolset nor Inno Setup was found in PATH."
    exit 1
}

# Build WiX MSI if candle.exe is available
$WixFailed = $false
if ($WiXFound) {
    Write-Host "Building WiX Installer (MSI)..." -ForegroundColor Green
    try {
        # xavier.wxs references PanelUIComponents, which only heat.exe defines.
        if (-not $HeatFound) { throw "heat.exe not found; cannot build the MSI without the Panel UI component group" }
        Write-Host "Harvesting Panel UI files with heat.exe..." -ForegroundColor Gray
        # -var makes heat emit $(var.PanelUISrc) paths; candle binds them to the source dir below.
        # PANELBUILDFOLDER is the nested panel-ui\build directory declared in xavier.wxs.
        & heat.exe dir "..\panel-ui\build" -dr PANELBUILDFOLDER -cg PanelUIComponents -gg -sreg -sfrag -srd -var var.PanelUISrc -out panel-ui-files.wxs
        if ($LASTEXITCODE -ne 0) { throw "heat.exe failed with exit code $LASTEXITCODE" }
        # -arch x64: components default to 32-bit otherwise, and ICE80 rejects them in the 64-bit ProgramFiles dir.
        & candle.exe -arch x64 "-dProductVersion=$Version" "-dPanelUISrc=..\panel-ui\build" xavier.wxs panel-ui-files.wxs
        if ($LASTEXITCODE -ne 0) { throw "candle.exe failed with exit code $LASTEXITCODE" }
        & light.exe xavier.wixobj panel-ui-files.wixobj -o "$DistDir\XavierInstaller.msi"
        if ($LASTEXITCODE -ne 0) { throw "light.exe failed with exit code $LASTEXITCODE" }
        Write-Host "Done! Created $DistDir\XavierInstaller.msi" -ForegroundColor Cyan
    } catch {
        # Logged, not thrown: a terminating error here would also skip the Inno Setup build.
        Write-Host "Failed to build WiX MSI installer: $_" -ForegroundColor Red
        $WixFailed = $true
    }
}

# Build Inno Setup EXE if iscc.exe is available
$InnoFailed = $false
if ($InnoFound) {
    Write-Host "Building Inno Setup Installer (EXE)..." -ForegroundColor Green
    try {
        & iscc.exe "/DMyAppVersion=$Version" setup.iss
        if ($LASTEXITCODE -ne 0) { throw "iscc.exe failed with exit code $LASTEXITCODE" }
        if (Test-Path "Output\XavierSetup.exe") {
            Copy-Item "Output\XavierSetup.exe" "$DistDir\XavierSetup.exe" -Force
        } elseif (Test-Path "XavierSetup.exe") {
            Copy-Item "XavierSetup.exe" "$DistDir\XavierSetup.exe" -Force
        } else {
            throw "iscc.exe succeeded but did not produce XavierSetup.exe"
        }
        if (-not (Test-Path -LiteralPath "$DistDir\XavierSetup.exe") -or (Get-Item -LiteralPath "$DistDir\XavierSetup.exe").Length -eq 0) {
            throw "XavierSetup.exe is missing or empty in $DistDir"
        }
        Write-Host "Done! Created $DistDir\XavierSetup.exe" -ForegroundColor Cyan
    } catch {
        Write-Host "Failed to build Inno Setup installer: $_" -ForegroundColor Red
        $InnoFailed = $true
    }
}

# Surface failed installer builds as a non-zero exit after both had their chance.
if ($WixFailed) { Write-Host "MSI was not produced (see above)." -ForegroundColor Red }
if ($InnoFailed) { Write-Host "EXE was not produced (see above)." -ForegroundColor Red }
if ($WixFailed -or $InnoFailed) { exit 1 }
