#requires -Version 7.4
<#
.SYNOPSIS
Build marslight.exe for release and pack it with its licences into a zip.
.DESCRIPTION
The C runtime is linked statically, so the program runs on a clean Windows
installation. Needs the build tools from docs/building.md, Git for Windows
and cargo-about. The zip and its checksum are written to
target/windows-release.
#>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows) { throw 'This script requires Windows.' }
$repo = (Resolve-Path "$PSScriptRoot/../..").Path
$triple = 'x86_64-pc-windows-msvc'
$work = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
$saved = $env:RUSTFLAGS, $env:MARSLIGHT_CONFIG_DIR
Push-Location $repo
try {
    # Unlike PowerShell and cargo, .NET would look for a relative path elsewhere.
    $target = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR ?? 'target', $repo)
    $version = (cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).packages[0].version
    # Naming the target keeps the flag away from build scripts and macros.
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    cargo build --locked --release --bin marslight --target $triple
    $exe = Join-Path $target "$triple/release/marslight.exe"
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe))
    if ($text -match '(?i)(vcruntime|msvcp)\d+\w*\.dll') { throw "marslight.exe still needs $($Matches[0])." }

    $name = "marslight-$version-windows-x86_64"
    $folder = Join-Path $work $name
    New-Item -ItemType Directory -Path $folder | Out-Null
    Copy-Item $exe $folder
    # A bare bash may be the one from WSL. Use the one that belongs to Git.
    $bash = Join-Path (git --exec-path) '../../../bin/bash.exe'
    & $bash packaging/notices.sh $triple ($folder -replace '\\', '/')

    $env:MARSLIGHT_CONFIG_DIR = Join-Path $work 'profile'
    $list = & "$folder/marslight.exe" list | Out-String
    if ($list.Trim() -ne 'No saved hosts.') { throw "The packaged program did not start: $list" }

    $out = Join-Path $target 'windows-release'
    New-Item -ItemType Directory -Path $out -Force | Out-Null
    $zip = Join-Path $out "$name.zip"
    Compress-Archive -Path $folder -DestinationPath $zip -Force
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    # The format of sha256sum, so that it can check the file on any system.
    [IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")
    Write-Output "Built $zip"
}
finally {
    $env:RUSTFLAGS, $env:MARSLIGHT_CONFIG_DIR = $saved
    Pop-Location
    if (Test-Path $work) { Remove-Item $work -Recurse -Force }
}
