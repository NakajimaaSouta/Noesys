# Builds Noesys (debug) and runs the web UI tests in headless Chrome or Edge.
# Uses a temporary folder and a pretend model, never your own chats or keys.
#   .\test-ui.ps1                 all tests
#   .\test-ui.ps1 -Only approval  only tests whose name contains "approval"
#   .\test-ui.ps1 -Exe x.exe      test that program instead of building one
param([string]$Only = '', [string]$Exe = '')

# Not 'Stop': cargo writes progress to stderr (see build.ps1).
$ErrorActionPreference = 'Continue'
if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
    Write-Host 'Node.js 22 or newer is needed: https://nodejs.org'
    exit 1
}

if (-not $Exe) {
    $env:Path = "$(Join-Path $env:USERPROFILE '.cargo\bin');$(Join-Path $env:USERPROFILE 'winlibs\mingw64\bin');$env:Path"
    # The same folder as in build.ps1, which says why it may have an older name.
    if (-not $env:CARGO_TARGET_DIR) {
        $data = '.noesys', '.lumen', '.orion', '.relay' | ForEach-Object { Join-Path $env:USERPROFILE $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
        if (-not $data) { $data = Join-Path $env:USERPROFILE '.noesys' }
        $env:CARGO_TARGET_DIR = Join-Path $data 'target'
    }
    cargo build --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml')
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $Exe = Join-Path $env:CARGO_TARGET_DIR 'debug\noesys.exe'
}

$nodeArgs = @((Join-Path $PSScriptRoot 'tests\ui\run.mjs'), $Exe)
if ($Only) { $nodeArgs += $Only }
& node $nodeArgs
exit $LASTEXITCODE
