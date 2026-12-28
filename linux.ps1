# Builds Noesys for Linux on this Windows PC: one program that needs nothing else, for any
# x86-64 distribution -> .\dist\Noesys-<version>-linux-x86_64.tar.gz
# Needs what build.ps1 needs. The first run also downloads Rust's Linux library (40 MB) and OpenSSL (14 MB).

# Not 'Stop': see build.ps1.
$ErrorActionPreference = 'Continue'
$target = 'x86_64-unknown-linux-musl'
$mingw = Join-Path $env:USERPROFILE 'winlibs\mingw64\bin'
$env:Path = "$(Join-Path $env:USERPROFILE '.cargo\bin');$mingw;$env:Path"
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$curl = Join-Path $env:SystemRoot 'System32\curl.exe'

function Stop-OnError($what) { if ($LASTEXITCODE) { Write-Host "$what failed."; exit 1 } }

# The same folder as build.ps1 uses, which explains it.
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
    $name = "Noesys-$version-linux-x86_64"
    $files = Join-Path $env:CARGO_TARGET_DIR 'linux-package'
    New-Item -ItemType Directory -Force $files, dist | Out-Null
    Copy-Item (Join-Path $env:CARGO_TARGET_DIR "$target\release\noesys"), README.md, LICENSE $files -Force
    # Windows can't mark a file as a program, so this list for tar says which one is.
    [IO.File]::WriteAllText("$files\list", "#mtree`n" + (-join ('noesys', 'README.md', 'LICENSE' | ForEach-Object {
        "$name/$_ type=file mode=$(if ($_ -eq 'noesys') { '0755' } else { '0644' }) uid=0 gid=0 contents=$_`n"
    })))
    & $tar -czf "dist\$name.tar.gz" -C $files '@list'
    Stop-OnError 'Packing'
    Write-Host "Built $PSScriptRoot\dist\$name.tar.gz"
} finally {
    Pop-Location
}
