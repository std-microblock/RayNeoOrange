<#
.SYNOPSIS
    Build, pack, and flash RayNeoOrange Rust firmware over 5-second BLE Fast OTA.

.DESCRIPTION
    Compiles `orange-firmware` (external static BTRD radio, linked at 0x10A92000),
    packs the ~167 KiB `orange-payload.bin` with ORNG CRC-32 header, pushes it to
    the connected Android companion phone, triggers `fast_ota`, and optionally
    verifies the freshly rebooted glasses with `watch_orange`.

.EXAMPLE
    .\tools\fast_ota.ps1
    .\tools\fast_ota.ps1 -Version "0.1.0-imu-test"
    .\tools\fast_ota.ps1 -NoFlash
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$Device = "",
    [string]$Target = "RayNeoOrange",
    [switch]$NoFlash,
    [switch]$SkipVerify
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$OutDir = Join-Path $RepoRoot "target\fast-ota"
$ElfPath = Join-Path $RepoRoot "target\thumbv8m.main-none-eabihf\release\orange-firmware"
$PayloadPath = Join-Path $OutDir "orange-payload.bin"

function Resolve-Adb {
    $cand = Join-Path $env:LOCALAPPDATA "Android\Sdk\platform-tools\adb.exe"
    if (Test-Path $cand) { return $cand }
    $cmd = Get-Command adb -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    throw "adb.exe not found (checked $cand and PATH)"
}

Write-Host "==> [1/4] Building orange-firmware (external BTRD, 0x10A92000)..." -ForegroundColor Cyan
$prevRustFlags = $env:RUSTFLAGS
$prevLinker = $env:ORANGE_LINKER_SCRIPT
$prevExtRadio = $env:ORANGE_BT_RADIO_EXTERNAL
$prevOsVer = $env:ORANGE_OS_VERSION

try {
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    $env:ORANGE_LINKER_SCRIPT = "link-mux-10813.ld"
    $env:ORANGE_BT_RADIO_EXTERNAL = "1"
    if ($Version -ne "") {
        $env:ORANGE_OS_VERSION = $Version
    } else {
        Remove-Item Env:ORANGE_OS_VERSION -ErrorAction SilentlyContinue
    }

    Push-Location $RepoRoot
    try {
        & cargo build -p orange-firmware --release --target thumbv8m.main-none-eabihf
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
} finally {
    if ($null -ne $prevRustFlags) { $env:RUSTFLAGS = $prevRustFlags } else { Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue }
    if ($null -ne $prevLinker) { $env:ORANGE_LINKER_SCRIPT = $prevLinker } else { Remove-Item Env:ORANGE_LINKER_SCRIPT -ErrorAction SilentlyContinue }
    if ($null -ne $prevExtRadio) { $env:ORANGE_BT_RADIO_EXTERNAL = $prevExtRadio } else { Remove-Item Env:ORANGE_BT_RADIO_EXTERNAL -ErrorAction SilentlyContinue }
    if ($null -ne $prevOsVer) { $env:ORANGE_OS_VERSION = $prevOsVer } else { Remove-Item Env:ORANGE_OS_VERSION -ErrorAction SilentlyContinue }
}

Write-Host "==> [2/4] Packing orange-payload.bin (--fast-only)..." -ForegroundColor Cyan
& python (Join-Path $PSScriptRoot "pack_dual_10813.py") `
    --fast-only `
    --orange-elf $ElfPath `
    --out-dir $OutDir
if ($LASTEXITCODE -ne 0) { throw "pack_dual_10813.py failed (exit $LASTEXITCODE)" }

if ($NoFlash) {
    Write-Host "Build & pack complete (-NoFlash): $PayloadPath" -ForegroundColor Green
    exit 0
}

$adb = Resolve-Adb
$adbArgs = @()
if ($Device -ne "") {
    $adbArgs += @("-s", $Device)
}

Write-Host "==> [3/4] Pushing orange-payload.bin to companion phone..." -ForegroundColor Cyan
$remoteDir = "/sdcard/Android/data/com.rayneoorange.companion/files/ota"
& $adb @adbArgs shell "mkdir -p $remoteDir" | Out-Null
& $adb @adbArgs push $PayloadPath "$remoteDir/orange-payload.bin"
if ($LASTEXITCODE -ne 0) { throw "adb push failed" }

Write-Host "==> [4/4] Triggering Fast Rust BLE OTA -> '$Target'..." -ForegroundColor Cyan
& $adb @adbArgs logcat -c
& $adb @adbArgs shell "am start -n com.rayneoorange.companion/.MainActivity --es action fast_ota --es target $Target" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "am start fast_ota failed" }

$deadline = (Get-Date).AddSeconds(60)
$otaLine = $null
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 1000
    $pidStr = (& $adb @adbArgs shell "pidof com.rayneoorange.companion").Trim()
    if (-not $pidStr) { continue }
    $pidFirst = ($pidStr -split '\s+')[0]
    $match = & $adb @adbArgs logcat -d --pid=$pidFirst | Select-String "FAST_OTA_RESULT:" | Select-Object -Last 1
    if ($match) {
        $otaLine = $match.Line
        break
    }
}

if (-not $otaLine) {
    throw "Timed out waiting for FAST_OTA_RESULT (60s). Check logcat on phone."
}
Write-Host $otaLine -ForegroundColor Green
if ($otaLine -notmatch "FAST_OTA_RESULT:\s*SUCCESS") {
    throw "Fast Rust OTA failed: $otaLine"
}

if ($SkipVerify) {
    exit 0
}

Write-Host "==> Waiting for ITCM NOR flash & warm reboot (5s)..." -ForegroundColor Cyan
Start-Sleep -Seconds 5
& $adb @adbArgs logcat -c
& $adb @adbArgs shell "am start -n com.rayneoorange.companion/.MainActivity --es action watch_orange --es target $Target" | Out-Null

$verifyDeadline = (Get-Date).AddSeconds(30)
$watchLine = $null
while ((Get-Date) -lt $verifyDeadline) {
    Start-Sleep -Milliseconds 1000
    $pidStr = (& $adb @adbArgs shell "pidof com.rayneoorange.companion").Trim()
    if (-not $pidStr) { continue }
    $pidFirst = ($pidStr -split '\s+')[0]
    $lines = & $adb @adbArgs logcat -d --pid=$pidFirst | Select-String "RayNeoOrange:"
    $done = $lines | Select-String "WATCH_ORANGE_RESULT:" | Select-Object -Last 1
    if ($done) {
        $watchLine = $done.Line
        $lines | Select-String "BootRecord:|BoardTelemetry:|WATCH_ORANGE_RESULT:" | ForEach-Object { Write-Host $_.Line -ForegroundColor Green }
        break
    }
}

if (-not $watchLine -or $watchLine -notmatch "WATCH_ORANGE_RESULT:\s*SUCCESS") {
    throw "Post-OTA watch_orange verification did not succeed ($watchLine)"
}
