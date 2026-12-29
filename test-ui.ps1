# Builds Noesys and runs the UI test suite in a temporary environment.
[CmdletBinding()]
param(
    [string]$Only = '',
    [string]$Exe = ''
)

$ErrorActionPreference = 'Continue'

function Stop-WithError {
    param([string]$Message)

    [Console]::Error.WriteLine($Message)
    exit 1
}

function Test-Node {
    $node = Get-Command node -ErrorAction SilentlyContinue
    if (-not $node) {
        Stop-WithError 'Node.js 22 or newer is required: https://nodejs.org'
    }

    $versionOutput = (& $node.Source --version 2>$null | Select-Object -First 1)
    if ($LASTEXITCODE -ne 0 -or $versionOutput -notmatch '^v([0-9]+)\.') {
        Stop-WithError 'Could not determine the installed Node.js version.'
    }

    $major = [int]$Matches[1]
    if ($major -lt 22) {
        Stop-WithError "Node.js 22 or newer is required (found $versionOutput)."
    }

    return $node.Source
}

function Get-NoesysTargetDirectory {
    if ($env:CARGO_TARGET_DIR) {
        return $env:CARGO_TARGET_DIR
    }

    $dataDirectory = '.noesys', '.lumen', '.orion', '.relay' |
        ForEach-Object { Join-Path $env:USERPROFILE $_ } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1

    if (-not $dataDirectory) {
        $dataDirectory = Join-Path $env:USERPROFILE '.noesys'
    }

    $env:CARGO_TARGET_DIR = Join-Path $dataDirectory 'target'
    return $env:CARGO_TARGET_DIR
}

$nodeExe = Test-Node

if (-not $Exe) {
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    $mingwBin = Join-Path $env:USERPROFILE 'winlibs\mingw64\bin'
    # Rust's setup may not have put its folder there.
    $env:Path = "$cargoBin;$mingwBin;$env:Path"

    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo) {
        Stop-WithError 'Rust/Cargo was not found. Install Rust from https://rustup.rs'
    }

    $asExe = Join-Path $mingwBin 'as.exe'
    if (-not (Test-Path $asExe)) {
        Stop-WithError "MinGW-w64 was not found at $mingwBin. Install WinLibs at https://winlibs.com."
    }

    $targetDirectory = Get-NoesysTargetDirectory

    Push-Location $PSScriptRoot
    try {
        & $cargo.Source build --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml')
        $buildExitCode = $LASTEXITCODE
    } finally {
        Pop-Location
    }

    if ($buildExitCode -ne 0) {
        exit $buildExitCode
    }

    $Exe = Join-Path $targetDirectory 'debug\noesys.exe'
} elseif (-not [System.IO.Path]::IsPathRooted($Exe)) {
    $Exe = Join-Path $PSScriptRoot $Exe
}

$resolvedExe = [System.IO.Path]::GetFullPath($Exe)
if (-not (Test-Path -LiteralPath $resolvedExe -PathType Leaf)) {
    Stop-WithError "Noesys executable was not found: $resolvedExe"
}

$testRunner = Join-Path $PSScriptRoot 'tests\ui\run.mjs'
if (-not (Test-Path -LiteralPath $testRunner -PathType Leaf)) {
    Stop-WithError "UI test runner was not found: $testRunner"
}

$nodeArguments = @($testRunner, $resolvedExe)
if ($Only) {
    $nodeArguments += $Only
}

& $nodeExe $nodeArguments
exit $LASTEXITCODE
