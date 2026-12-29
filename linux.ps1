# Builds Noesys for Linux (x86-64) on this Windows PC:
#   .\dist\noesys_<version>_amd64.deb        for Debian, Ubuntu, Mint and others made from them
#   .\dist\Noesys-<version>-x86_64.AppImage  one file that runs on any distribution
# Needs what build.ps1 needs. The first run also downloads Rust's Linux library (40 MB), OpenSSL
# (14 MB) and the AppImage runtime (1 MB).

# Not 'Stop': cargo writes its progress to stderr, which Windows PowerShell would take for an error.
$ErrorActionPreference = 'Continue'
$target = 'x86_64-unknown-linux-musl'
$mingw = Join-Path $env:USERPROFILE 'winlibs\mingw64\bin'
$env:Path = "$(Join-Path $env:USERPROFILE '.cargo\bin');$mingw;$env:Path"
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$curl = Join-Path $env:SystemRoot 'System32\curl.exe'

function Stop-OnError($what) { if ($LASTEXITCODE) { Write-Host "$what failed."; exit 1 } }

# The same folder as build.ps1 uses, inside the app's data folder, under whichever of its names that
# has. A new .noesys next to an older one would hide the user's chats.
if (-not $env:CARGO_TARGET_DIR) {
    $data = '.noesys', '.lumen', '.orion', '.relay' | ForEach-Object { Join-Path $env:USERPROFILE $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $data) { $data = Join-Path $env:USERPROFILE '.noesys' }
    $env:CARGO_TARGET_DIR = Join-Path $data 'target'
}

if ((rustup target list --installed) -notcontains $target) { rustup target add $target; Stop-OnError 'Getting Rust''s Linux library' }

# On Linux TLS comes from OpenSSL. Alpine Linux has it in the form that goes into the program itself.
$ssl = Join-Path $env:CARGO_TARGET_DIR 'linux-openssl'
if (-not (Test-Path "$ssl\done")) {
    $repo = 'https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/x86_64'
    New-Item -ItemType Directory -Force $ssl | Out-Null
    & $curl -fL --compressed --progress-bar --retry 5 --retry-all-errors "$repo/" -o "$ssl\packages.html"
    Stop-OnError 'Reading the list of Alpine''s packages'
    $list = Get-Content "$ssl\packages.html" -Raw
    # Only these folders: the packages also hold links, which Windows can't always make.
    $parts = [ordered]@{ 'openssl-dev' = 'usr/include'; 'openssl-libs-static' = 'usr/lib' }
    foreach ($package in $parts.Keys) {
        $file = [regex]::Match($list, "$package-[0-9][\w.]*-r[0-9]+\.apk").Value
        & $curl -fL --progress-bar --retry 5 --retry-all-errors "$repo/$file" -o "$ssl\$package.apk"
        Stop-OnError "Downloading $package"
        & $tar -xzf "$ssl\$package.apk" -C $ssl $parts[$package]
        Stop-OnError "Unpacking $package"
    }
    # Its debug data is compressed in a way that Rust's linker can't read.
    $objcopy = Get-ChildItem "$(rustc --print sysroot)\lib\rustlib\*\bin\rust-objcopy.exe" | Select-Object -First 1
    foreach ($lib in 'libssl.a', 'libcrypto.a') { & $objcopy.FullName --strip-debug "$ssl\usr\lib\$lib"; Stop-OnError "Preparing $lib" }
    New-Item -ItemType File "$ssl\done" | Out-Null
}

# Every AppImage starts with this small program, which opens the rest. Always this version, checked by its fingerprint.
$runtime = Join-Path $env:CARGO_TARGET_DIR 'appimage-runtime-20251108'
if (-not (Test-Path $runtime)) {
    & $curl -fL --progress-bar --retry 5 --retry-all-errors 'https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64' -o "$runtime.part"
    Stop-OnError 'Downloading the AppImage runtime'
    if ((Get-FileHash "$runtime.part" -Algorithm SHA256).Hash -ne '2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d') {
        Remove-Item "$runtime.part"
        Write-Host 'The downloaded AppImage runtime is not the expected file.'
        exit 1
    }
    Move-Item "$runtime.part" $runtime
}

$env:OPENSSL_STATIC = '1'
$env:OPENSSL_LIB_DIR = "$ssl\usr\lib"
$env:OPENSSL_INCLUDE_DIR = "$ssl\usr\include"
$env:CC_x86_64_unknown_linux_musl = 'gcc' # only to read OpenSSL's version from its headers
$env:CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = 'rust-lld' # comes with Rust

Push-Location $PSScriptRoot
try {
    cargo build --release --locked --target $target --bin noesys
    Stop-OnError 'The build'
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
    New-Item -ItemType Directory -Force dist | Out-Null
    # Makes both files, see linux\src\main.rs.
    cargo run --release --locked --quiet --manifest-path linux\Cargo.toml -- "$env:CARGO_TARGET_DIR\$target\release\noesys" $runtime $version "$PSScriptRoot\dist"
    Stop-OnError 'Packing'
} finally {
    Pop-Location
}
