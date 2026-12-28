# Builds Noesys for Windows.
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$Test
)

$ErrorActionPreference = 'Continue'

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$mingwBin = Join-Path $env:USERPROFILE 'winlibs\mingw64\bin'
$mingwAssembler = Join-Path $mingwBin 'as.exe'

function Fail {
    param([string]$Message)

    [Console]::Error.WriteLine($Message)
    exit 1
}

function Get-TargetDirectory {
    if ($env:CARGO_TARGET_DIR) {
        return $env:CARGO_TARGET_DIR
    }

    $knownFolders = '.noesys', '.lumen', '.orion', '.relay'
    $dataFolder = $knownFolders |
        ForEach-Object { Join-Path $env:USERPROFILE $_ } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1

    if (-not $dataFolder) {
        $dataFolder = Join-Path $env:USERPROFILE '.noesys'
    }

    $env:CARGO_TARGET_DIR = Join-Path $dataFolder 'target'
    return $env:CARGO_TARGET_DIR
}

function Copy-BuildFile {
    param(
        [Parameter(Mandatory)]
        [string]$Source,

        [Parameter(Mandatory)]
        [string]$Destination
    )

    try {
        Copy-Item $Source $Destination -Force -ErrorAction Stop
    } catch {
        Fail "Could not copy '$Source' to '$Destination': $($_.Exception.Message)"
    }
}

if (-not (Test-Path $mingwAssembler)) {
    Fail "MinGW-w64 was not found at $mingwBin. Install WinLibs from https://winlibs.com."
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Fail 'Cargo was not found. Install Rust from https://rustup.rs.'
}

$env:Path = "$cargoBin;$mingwBin;$env:Path"
$targetDirectory = Get-TargetDirectory
$profile = if ($Release) { 'release' } else { 'debug' }
$releaseFlag = if ($Release) { '--release' } else { $null }

Push-Location $PSScriptRoot
try {
    if ($Test) {
        cargo test
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }
    }

    if ($Release) {
        cargo build --release
    } else {
        cargo build
    }

    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
} finally {
    Pop-Location
}

$sourceFolder = Join-Path $targetDirectory $profile
$destinationFolder = Join-Path $PSScriptRoot 'bin'

New-Item -ItemType Directory -Force $destinationFolder | Out-Null

try {
    Copy-BuildFile (Join-Path $sourceFolder 'noesys.exe') $destinationFolder
    Copy-BuildFile (Join-Path $sourceFolder 'noesys-desktop.exe') $destinationFolder
} catch {
    Fail "Could not copy the build to '$destinationFolder'. Close Noesys if it is currently running."
}

$webViewLoader = Get-ChildItem (Join-Path $sourceFolder 'build') -Recurse -Filter 'WebView2Loader.dll' -ErrorAction SilentlyContinue |
    Where-Object { $_.Directory.Name -eq 'x64' } |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1

if (-not $webViewLoader) {
    Fail 'WebView2Loader.dll was not found in the build output.'
}

try {
    Copy-Item $webViewLoader.FullName $destinationFolder -Force -ErrorAction Stop
    Copy-Item $webViewLoader.FullName $sourceFolder -Force -ErrorAction Stop
} catch {
    Fail "Could not copy WebView2Loader.dll: $($_.Exception.Message)"
}

Write-Host "Built:"
Write-Host "  $destinationFolder\noesys.exe"
Write-Host "  $destinationFolder\noesys-desktop.exe"
