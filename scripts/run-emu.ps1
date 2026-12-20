param(
    [ValidateSet('1.0.4.12', '1.0.7.15', 'custom')]
    [string]$Target = '1.0.4.12',
    [string]$CustomPath = '',
    [switch]$Headless,
    [int]$Milliseconds = 25000
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$emu = Join-Path $root 'emulator'
$local = Join-Path $emu '.local'
$py = Join-Path $local 'companion-win\Scripts\python.exe'
$env:RENODE = Join-Path $local 'tools\renode-1.17.1-windows\renode_1.17.1-portable\renode.exe'
$env:TEMP = $env:TMP = Join-Path $local 'tmp'

$fwDir = switch ($Target) {
    '1.0.4.12' { Join-Path $local 'firmware\strix-1.0.4.12' }
    '1.0.7.15' { Join-Path $local 'firmware\strix-1.0.7.15' }
    'custom'   {
        if (-not $CustomPath) { throw 'Specify -CustomPath when using -Target custom' }
        (Resolve-Path $CustomPath).Path
    }
}

if ($Headless) {
    $argsList = @('-B', (Join-Path $emu 'scripts\boot-ap.py'), $fwDir, '--milliseconds', "$Milliseconds")
    if ($Target -ne 'custom') {
        $argsList += @('--resources', '--fonts', (Join-Path $local 'fonts'))
    }
    & $py @argsList
} else {
    $argsList = @('-B', (Join-Path $PSScriptRoot 'viewer.py'), $fwDir)
    if ($Target -eq 'custom') {
        $argsList += '--no-resources'
    }
    & $py @argsList
}
