# Builds the release binaries and packages them into a Windows installer.
# Output: dist\Noesys-<version>-Setup.exe
param([switch]$SkipBuild)

$ErrorActionPreference = 'Continue'
$root = $PSScriptRoot

if (-not $SkipBuild) {
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'build.ps1') -Release
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}

$iscc = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe'
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) {
    Write-Host 'Inno Setup 6 not found. Install it with: winget install JRSoftware.InnoSetup'
    exit 1
}

& $iscc (Join-Path $root 'installer\noesys.iss')
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$setup = Get-ChildItem (Join-Path $root 'dist') -Filter 'Noesys-*-Setup.exe' |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
Write-Host "Installer: $($setup.FullName)"
