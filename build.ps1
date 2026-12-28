# Builds noesys on Windows with the Rust GNU toolchain.
# The GNU toolchain needs a MinGW-w64 `as`/`dlltool`; this script puts
# WinLibs (extracted to ~/winlibs) on PATH for the build only.
param([switch]$Release, [switch]$Test)

# Not 'Stop': cargo writes progress to stderr, which PowerShell 5.1 would
# turn into terminating errors. Exit codes are checked explicitly instead.
$ErrorActionPreference = 'Continue'
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$mingw = Join-Path $env:USERPROFILE 'winlibs\mingw64\bin'
if (-not (Test-Path (Join-Path $mingw 'as.exe'))) {
    Write-Host "MinGW-w64 not found at $mingw. Install WinLibs (https://winlibs.com) there, or use the MSVC toolchain with Visual Studio Build Tools."
    exit 1
}
$env:Path = "$cargoBin;$mingw;$env:Path"

# dlltool breaks on paths with spaces, so keep build output in a space-free folder: the app's
# own, under whichever of its names it has. The app gives an older one the new name when it
# starts, but only if there is no .noesys yet: made here, it would hide the user's chats.
if (-not $env:CARGO_TARGET_DIR) {
    $data = '.noesys', '.lumen', '.orion', '.relay' | ForEach-Object { Join-Path $env:USERPROFILE $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $data) { $data = Join-Path $env:USERPROFILE '.noesys' }
    $env:CARGO_TARGET_DIR = Join-Path $data 'target'
}

Push-Location $PSScriptRoot
try {
    if ($Test) { cargo test; if ($LASTEXITCODE) { exit $LASTEXITCODE } }
    if ($Release) { cargo build --release } else { cargo build }
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $profile = if ($Release) { 'release' } else { 'debug' }
    $exe = Join-Path $env:CARGO_TARGET_DIR "$profile\noesys.exe"
    $dest = Join-Path $PSScriptRoot 'bin'
    New-Item -ItemType Directory -Force $dest | Out-Null
    # A running Noesys locks its files: say so instead of leaving the old program in bin.
    try {
        Copy-Item $exe $dest -Force -ErrorAction Stop
        Copy-Item (Join-Path $env:CARGO_TARGET_DIR "$profile\noesys-desktop.exe") $dest -Force -ErrorAction Stop
    } catch {
        Write-Host "Could not copy the new build to ${dest}: $($_.Exception.Message) Close Noesys if it is running from there."
        exit 1
    }
    # The GNU build of the desktop window loads WebView2Loader.dll (Microsoft's
    # WebView2 SDK, shipped in the webview2-com-sys crate): keep it next to noesys.exe.
    $loader = Get-ChildItem (Join-Path $env:CARGO_TARGET_DIR "$profile\build") -Recurse -Filter WebView2Loader.dll -ErrorAction SilentlyContinue |
        Where-Object { $_.Directory.Name -eq 'x64' } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $loader) { Write-Host "WebView2Loader.dll not found in the build output"; exit 1 }
    Copy-Item $loader.FullName $dest -Force
    Copy-Item $loader.FullName (Join-Path $env:CARGO_TARGET_DIR $profile) -Force
    Write-Host "Built $dest\noesys.exe and $dest\noesys-desktop.exe"
} finally {
    Pop-Location
}
