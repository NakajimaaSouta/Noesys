# Builds and packages Noesys as a Windows installer.
[CmdletBinding()]
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Continue'

function Fail {
    param([string]$Message)

    [Console]::Error.WriteLine($Message)
    exit 1
}

function Find-InnoSetup {
    $possiblePaths = @(
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe'
    )

    return $possiblePaths |
        Where-Object { $_ -and (Test-Path -LiteralPath $_) } |
        Select-Object -First 1
}

# Build the release executables before creating the installer.
if (-not $SkipBuild) {
    $buildScript = Join-Path $PSScriptRoot 'build.ps1'

    if (-not (Test-Path -LiteralPath $buildScript -PathType Leaf)) {
        Fail "Build script was not found: $buildScript"
    }

    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $buildScript -Release
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
}

$iscc = Find-InnoSetup
if (-not $iscc) {
    Fail 'Inno Setup 6 was not found. Install it with: winget install JRSoftware.InnoSetup'
}

$innoScript = Join-Path $PSScriptRoot 'installer\noesys.iss'
if (-not (Test-Path -LiteralPath $innoScript -PathType Leaf)) {
    Fail "Inno Setup script was not found: $innoScript"
}

& $iscc $innoScript
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$setup = Get-ChildItem (Join-Path $PSScriptRoot 'dist') -Filter 'Noesys-*-Setup.exe' -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1

if (-not $setup) {
    Fail 'Inno Setup completed without producing an installer in dist.'
}

Write-Host "Installer: $($setup.FullName)"
