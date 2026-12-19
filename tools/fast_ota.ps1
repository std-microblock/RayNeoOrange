<#
.SYNOPSIS
    Build, pack, and flash RayNeoOrange Rust firmware over 5-second BLE Fast OTA.

.DESCRIPTION
    Compiles `orange-firmware` (external static BTRD radio, linked at 0x10A92000),
    packs the ~167 KiB `orange-payload.bin` with ORNG CRC-32 header, pushes it to
    the connected Android companion phone (mirroring to both `com.rayneoorange.os`
    and `/sdcard/Download/RayNeoOrange/` so either companion app can flash it directly),
    triggers `fast_ota` on `-CompanionPkg`, and optionally verifies the freshly
    rebooted glasses with `watch_orange`.

.EXAMPLE
    .\tools\fast_ota.ps1
    .\tools\fast_ota.ps1 -Version "0.1.0-imu-test"
    .\tools\fast_ota.ps1 -CompanionPkg com.rayneoorange.os
    .\tools\fast_ota.ps1 -CompanionPkg com.rayneoorange.os -WatchOnly
    .\tools\fast_ota.ps1 -NoFlash
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$Device = "",
    [string]$Target = "RayNeoOrange",
    [ValidateSet("com.rayneoorange.companion", "com.rayneoorange.os")]
    [string]$CompanionPkg = "com.rayneoorange.companion",
    [switch]$NoFlash,
    [switch]$SkipVerify,
    [switch]$WatchOnly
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

function Get-PackagePid {
    param(
        [string]$Adb,
        [string[]]$AdbArgs,
        [string]$Pkg
    )
    $pidRaw = (& $Adb @AdbArgs shell "pidof $Pkg" 2>$null)
    if (-not $pidRaw) { return $null }
    $pidStr = ($pidRaw -join " ").Trim()
    if (-not $pidStr) { return $null }
    return ($pidStr -split '\s+')[0]
}

function Test-PackageInstalled {
    param(
        [string]$Adb,
        [string[]]$AdbArgs,
        [string]$Pkg
    )
    $out = (& $Adb @AdbArgs shell "pm path $Pkg" 2>$null)
    if (-not $out) { return $false }
    return (($out -join "`n") -match "package:")
}

function Invoke-WatchOrange {
    param(
        [string]$Adb,
        [string[]]$AdbArgs,
        [string]$Pkg,
        [string]$TargetName,
        [int]$TimeoutSeconds = 45
    )
    Write-Host "==> Running watch_orange verification via $Pkg -> '$TargetName'..." -ForegroundColor Cyan
    & $Adb @AdbArgs logcat -c
    & $Adb @AdbArgs shell "am start -n $Pkg/.MainActivity --es action watch_orange --es target $TargetName" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "am start watch_orange failed ($Pkg)" }

    $verifyDeadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $watchLine = $null
    while ((Get-Date) -lt $verifyDeadline) {
        Start-Sleep -Milliseconds 1000
        $pidFirst = Get-PackagePid -Adb $Adb -AdbArgs $AdbArgs -Pkg $Pkg
        if (-not $pidFirst) { continue }
        # Matches both legacy `RayNeoOrange:` (com.rayneoorange.companion) and `RayNeoOrangeOS:` (com.rayneoorange.os)
        $lines = & $Adb @AdbArgs logcat -d --pid=$pidFirst | Select-String -Pattern "RayNeoOrange(?:OS)?:"
        $done = $lines | Select-String "WATCH_ORANGE_RESULT:" | Select-Object -Last 1
        if ($done) {
            $watchLine = $done.Line
            $lines | Select-String -Pattern "BootRecord:|BoardTelemetry:|WATCH_ORANGE_RESULT:" | ForEach-Object {
                Write-Host $_.Line -ForegroundColor Green
            }
            break
        }
    }

    if (-not $watchLine -or $watchLine -notmatch "WATCH_ORANGE_RESULT:\s*SUCCESS") {
        throw "Post-OTA watch_orange verification did not succeed ($watchLine)"
    }
}

if ($WatchOnly) {
    $adb = Resolve-Adb
    $adbArgs = @()
    if ($Device -ne "") {
        $adbArgs += @("-s", $Device)
    }
    Invoke-WatchOrange -Adb $adb -AdbArgs $adbArgs -Pkg $CompanionPkg -TargetName $Target
    exit 0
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

Write-Host "==> [3/4] Pushing orange-payload.bin to companion phone ($CompanionPkg)..." -ForegroundColor Cyan
$remoteDir = "/sdcard/Android/data/$CompanionPkg/files/ota"
$remoteFile = "$remoteDir/orange-payload.bin"
& $adb @adbArgs shell "mkdir -p $remoteDir" | Out-Null
& $adb @adbArgs push $PayloadPath $remoteFile
if ($LASTEXITCODE -ne 0) { throw "adb push failed ($remoteFile)" }

# Mirror-copy into com.rayneoorange.os external ota folder if installed (so tapping "推送 Fast Rust OTA" always uses the latest build)
$osCompanionPkg = "com.rayneoorange.os"
if ($CompanionPkg -ne $osCompanionPkg -and (Test-PackageInstalled -Adb $adb -AdbArgs $adbArgs -Pkg $osCompanionPkg)) {
    $osMirrorDir = "/sdcard/Android/data/$osCompanionPkg/files/ota"
    $osMirrorFile = "$osMirrorDir/orange-payload.bin"
    Write-Host "    Mirroring -> $osMirrorFile" -ForegroundColor DarkCyan
    & $adb @adbArgs shell "mkdir -p $osMirrorDir" | Out-Null
    & $adb @adbArgs push $PayloadPath $osMirrorFile
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Mirror push to $osMirrorFile failed (exit $LASTEXITCODE); continuing."
    }
}

# Mirror-copy into shared /sdcard/Download/RayNeoOrange/ (checked first by both companion apps)
$dlMirrorDir = "/sdcard/Download/RayNeoOrange"
$dlMirrorFile = "$dlMirrorDir/orange-payload.bin"
Write-Host "    Mirroring -> $dlMirrorFile" -ForegroundColor DarkCyan
& $adb @adbArgs shell "mkdir -p $dlMirrorDir" | Out-Null
& $adb @adbArgs push $PayloadPath $dlMirrorFile
if ($LASTEXITCODE -ne 0) {
    Write-Warning "Mirror push to $dlMirrorFile failed (exit $LASTEXITCODE); continuing."
}

Write-Host "==> [4/4] Triggering Fast Rust BLE OTA via $CompanionPkg -> '$Target'..." -ForegroundColor Cyan
& $adb @adbArgs logcat -c
& $adb @adbArgs shell "am start -n $CompanionPkg/.MainActivity --es action fast_ota --es target $Target --es file $remoteFile" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "am start fast_ota failed ($CompanionPkg)" }

$deadline = (Get-Date).AddSeconds(60)
$otaLine = $null
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 1000
    $pidFirst = Get-PackagePid -Adb $adb -AdbArgs $adbArgs -Pkg $CompanionPkg
    if (-not $pidFirst) { continue }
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
Invoke-WatchOrange -Adb $adb -AdbArgs $adbArgs -Pkg $CompanionPkg -TargetName $Target
