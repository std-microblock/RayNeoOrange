<#
.SYNOPSIS
  One-command build, pack, push, and safe AP-only Dual-Payload 1.0.8.13 OTA flasher via ADB Android Companion.
.EXAMPLE
  .\scripts\flash_trial.ps1                  # Build + pack + push + flash + wait for RayNeoOrange RAM log
  .\scripts\flash_trial.ps1 -SkipBuild       # Push already-built bundle + flash + wait for RayNeoOrange RAM log
  .\scripts\flash_trial.ps1 -NoWatch         # Stop right after OTA transfer finishes
#>
param(
    [string]$Device = "d17d3990",
    [string]$Target = "",
    [switch]$SkipBuild,
    [switch]$NoWatch
)

$ErrorActionPreference = "Stop"
$adb = "$env:LOCALAPPDATA\Android\Sdk\platform-tools\adb.exe"
$py  = "d:\RayNeoOrange\emulator\.local\companion-win\Scripts\python.exe"
$dualDir = "d:\RayNeoOrange\firmware\target\orange-10813-dual"
$otaPhoneDir = "/sdcard/Android/data/com.rayneoorange.companion/files/ota"

if (-not $SkipBuild) {
    Write-Host "=== [1/4] Building OrangeBootMux + RayNeoOrange (link-mux-10813.ld) ===" -ForegroundColor Cyan
    Push-Location "d:\RayNeoOrange\firmware"
    try {
        cargo build --release -p orange-mux
        if ($LASTEXITCODE -ne 0) { throw "orange-mux build failed" }
        $env:ORANGE_LINKER_SCRIPT = "link-mux-10813.ld"
        $env:ORANGE_BT_RADIO_EXTERNAL = "1"
        if (-not $env:ORANGE_OS_VERSION) { $env:ORANGE_OS_VERSION = "0.5.0-os" }
        cargo build --release -p orange-firmware --target thumbv8m.main-none-eabihf
        if ($LASTEXITCODE -ne 0) { throw "orange-firmware build failed" }
    } finally {
        Remove-Item Env:\ORANGE_LINKER_SCRIPT -ErrorAction SilentlyContinue
        Remove-Item Env:\ORANGE_BT_RADIO_EXTERNAL -ErrorAction SilentlyContinue
        Pop-Location
    }

    Write-Host "=== [2/4] Packing 1.0.8.13 Dual-Payload AP (with Boot 2 auto-reboot hook) ===" -ForegroundColor Cyan
    & $py "d:\RayNeoOrange\firmware\tools\pack_dual_10813.py" `
        --stock-ap "d:\RayNeoOrange\emulator\.local\firmware\strix-1.0.8.13\nuttx_ap.bin" `
        --mux-elf "d:\RayNeoOrange\firmware\target\thumbv8m.main-none-eabihf\release\orange-mux" `
        --orange-elf "d:\RayNeoOrange\firmware\target\thumbv8m.main-none-eabihf\release\orange-firmware" `
        --out-dir $dualDir
    if ($LASTEXITCODE -ne 0) { throw "pack_dual_10813.py failed" }
}

Write-Host "=== [3/4] Pushing verified AP-only bundle to phone ($Device) ===" -ForegroundColor Cyan
& $adb -s $Device shell "mkdir -p $otaPhoneDir" | Out-Null
& $adb -s $Device push "$dualDir\OtaFileInfo.json" "$otaPhoneDir/OtaFileInfo.json"
& $adb -s $Device push "$dualDir\nuttx_ap.bin" "$otaPhoneDir/nuttx_ap.bin"
if ($LASTEXITCODE -ne 0) { throw "adb push failed" }

Write-Host "=== [4/4] Triggering Safe AP-Only OTA flash on phone ($Device) ===" -ForegroundColor Cyan
& $adb -s $Device logcat -c
$intentArgs = @("shell", "am", "start", "-n", "com.rayneoorange.companion/.MainActivity", "--es", "action", "flash_ota")
if ($Target) { $intentArgs += @("--es", "target", $Target) }
& $adb -s $Device @intentArgs | Out-Null

# Stream live logcat until OTA_RESULT appears
$otaOk = $false
$proc = Start-Process -FilePath $adb -ArgumentList @("-s", $Device, "logcat", "-v", "time", "-s", "RayNeoOrange") -NoNewWindow -RedirectStandardOutput "$env:TEMP\rayneo_ota_stream.log" -PassThru
$seen = 0
try {
    $deadline = (Get-Date).AddMinutes(8)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 400
        if (Test-Path "$env:TEMP\rayneo_ota_stream.log") {
            $lines = Get-Content "$env:TEMP\rayneo_ota_stream.log" -ErrorAction SilentlyContinue
            if ($lines -and $lines.Count -gt $seen) {
                for ($i = $seen; $i -lt $lines.Count; $i++) {
                    $line = $lines[$i]
                    Write-Host $line
                    if ($line -match "OTA_RESULT:\s*SUCCESS") { $otaOk = $true; break }
                    if ($line -match "OTA_RESULT:\s*FAILED")  { throw "OTA failed: $line" }
                }
                $seen = $lines.Count
                if ($otaOk) { break }
            }
        }
    }
    if (-not $otaOk) { throw "Timed out waiting for OTA_RESULT" }
} finally {
    if ($proc -and -not $proc.HasExited) { $proc.Kill() }
}

if (-not $NoWatch) {
    Write-Host "`n=== [Auto-Watch] OTA uploaded! Recovery -> Boot 2 confirm (~35s) -> Auto-Reboot -> Boot 3 (RayNeoOrange)! ===" -ForegroundColor Green
    Write-Host "Waiting 20s before scanning for 'RayNeoOrange' BLE (90s scan window)..." -ForegroundColor Yellow
    Start-Sleep -Seconds 20
    & $adb -s $Device logcat -c
    & $adb -s $Device shell "am start -n com.rayneoorange.companion/.MainActivity --es action watch_orange" | Out-Null

    $watchDone = $false
    $proc2 = Start-Process -FilePath $adb -ArgumentList @("-s", $Device, "logcat", "-v", "time", "-s", "RayNeoOrange") -NoNewWindow -RedirectStandardOutput "$env:TEMP\rayneo_watch_stream.log" -PassThru
    $seen2 = 0
    try {
        $deadline2 = (Get-Date).AddSeconds(130)
        while ((Get-Date) -lt $deadline2) {
            Start-Sleep -Milliseconds 400
            if (Test-Path "$env:TEMP\rayneo_watch_stream.log") {
                $lines = Get-Content "$env:TEMP\rayneo_watch_stream.log" -ErrorAction SilentlyContinue
                if ($lines -and $lines.Count -gt $seen2) {
                    for ($i = $seen2; $i -lt $lines.Count; $i++) {
                        $line = $lines[$i]
                        Write-Host $line
                        if ($line -match "WATCH_ORANGE_RESULT:") { $watchDone = $true; break }
                    }
                    $seen2 = $lines.Count
                    if ($watchDone) { break }
                }
            }
        }
    } finally {
        if ($proc2 -and -not $proc2.HasExited) { $proc2.Kill() }
    }
}
