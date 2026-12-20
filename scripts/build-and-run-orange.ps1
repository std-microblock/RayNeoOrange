param(
    [switch]$Headless,
    [int]$Milliseconds = 2500
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$ws = Join-Path $root 'firmware'
$py = Join-Path $root 'emulator\.local\companion-win\Scripts\python.exe'
$simDir = Join-Path $ws 'target\orange-sim'

Write-Host "=== [1/3] Building RayNeoOrange (thumbv8m.main-none-eabihf, release) ==="
Push-Location $ws
cargo build --release -p orange-firmware
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

Write-Host "=== [2/3] Packing BES1700 v5 AP image ==="
& $py (Join-Path $ws 'tools\pack_image.py') (Join-Path $ws 'target\thumbv8m.main-none-eabihf\release\orange-firmware') $simDir
if ($LASTEXITCODE -ne 0) { throw "pack_image failed" }
Pop-Location

Write-Host "=== [3/3] Launching Renode Simulator ==="
$runEmu = Join-Path $PSScriptRoot 'run-emu.ps1'
if ($Headless) {
    & $runEmu -Target custom -CustomPath $simDir -Headless -Milliseconds $Milliseconds
} else {
    & $runEmu -Target custom -CustomPath $simDir
}
