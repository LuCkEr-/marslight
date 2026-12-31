#requires -Version 7.4

<#
.SYNOPSIS
Build marslight.exe for release and pack it with its licences into a zip and a
setup program.
.DESCRIPTION
The C runtime is linked statically, so the program runs on a clean Windows
installation. Needs the build tools from docs/building.md, Git for Windows,
cargo-about and Inno Setup 6.7. Both packages and their checksums are written
to target/windows-release.
#>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows) { throw 'This script requires Windows.' }

function Find-InnoSetup {
    if ($env:ISCC) {
        if (Test-Path $env:ISCC -PathType Leaf) { return $env:ISCC }
        throw "ISCC names $env:ISCC, but there is no such file."
    }
    $command = Get-Command ISCC.exe -ErrorAction Ignore
    if ($command) { return $command.Source }
    foreach ($place in ${env:ProgramFiles(x86)}, $env:ProgramFiles, "$env:LOCALAPPDATA/Programs") {
        $compiler = "$place/Inno Setup 6/ISCC.exe"
        if (Test-Path $compiler) { return $compiler }
    }
    throw @'
Inno Setup is missing. It makes the setup program. Install version 6.7 or newer
from https://jrsoftware.org/isdl.php, then build the packages again. If it is
in an unusual folder, set ISCC to the path of its ISCC.exe.
'@
}

function Assert-Starts([string] $Folder) {
    $list = & "$Folder/marslight.exe" list | Out-String
    if ($list.Trim() -ne 'No saved hosts.') { throw "The packaged program did not start: $list" }
}

function Get-Contents([string] $Folder) {
    foreach ($file in Get-ChildItem $Folder -Recurse -File) {
        "$([IO.Path]::GetRelativePath($Folder, $file.FullName)) $((Get-FileHash $file).Hash)"
    }
}

$repo = (Resolve-Path "$PSScriptRoot/../..").Path
$triple = 'x86_64-pc-windows-msvc'
$work = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
$saved = $env:RUSTFLAGS, $env:MARSLIGHT_CONFIG_DIR, $env:MARSLIGHT_PACKAGE
Push-Location $repo
try {
    # The build takes minutes, so look for this one first.
    $compiler = Find-InnoSetup
    # Unlike PowerShell and cargo, .NET would look for a relative path elsewhere.
    $target = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR ?? 'target', $repo)
    $package = (cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).packages[0]
    $version = $package.version
    # Naming the target keeps the flag away from build scripts and macros.
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    # Tells the program that it can update itself with a setup program.
    $env:MARSLIGHT_PACKAGE = 'windows'
    $messages = cargo build --locked --release --bin marslight --target $triple --message-format json-render-diagnostics |
        ConvertFrom-Json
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
    Assert-Starts $folder

    # build.rs draws the icon and leaves it in its output folder.
    $artwork = ($messages |
            Where-Object { $_.reason -eq 'build-script-executed' -and $_.package_id -eq $package.id }).out_dir
    & $compiler /Q "/O$work" "/F$name-setup" "/DVersion=$version" "/DRepository=$($package.repository)" `
        "/DFolder=$folder" "/DArtwork=$artwork" packaging/windows/setup.iss
    $setup = Join-Path $work "$name-setup.exe"
    $built = (Get-Item $setup).VersionInfo.ProductVersion.Trim()
    if ($built -ne $version) { throw "The setup program says it is version $built instead of $version." }
    # As if it updated a copy from the zip. That leaves the Start menu and the
    # installed apps of this computer alone. tests/windows-setup.ps1 does the rest.
    $installed = Join-Path $work 'installed'
    $run = Start-Process $setup -Wait -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES',
    '/NORESTART', '/update=portable', "/DIR=`"$installed`"", "/LOG=`"$work\setup.log`""
    if ($run.ExitCode) { throw "The setup program failed ($($run.ExitCode)):`n$(Get-Content "$work\setup.log" -Raw)" }
    $difference = Compare-Object (Get-Contents $folder) (Get-Contents $installed)
    if ($difference) { throw "The setup program and the zip differ:`n$($difference | Out-String)" }
    Assert-Starts $installed

    $out = Join-Path $target 'windows-release'
    New-Item -ItemType Directory -Path $out -Force | Out-Null
    Compress-Archive -Path $folder -DestinationPath "$out/$name.zip" -Force
    Move-Item $setup $out -Force
    foreach ($file in "$name.zip", "$name-setup.exe") {
        $hash = (Get-FileHash "$out/$file" -Algorithm SHA256).Hash.ToLowerInvariant()
        # The format of sha256sum, so that it can check the file on any system.
        [IO.File]::WriteAllText("$out/$file.sha256", "$hash  $file`n")
        Write-Output "Built $(Join-Path $out $file)"
    }
}
finally {
    $env:RUSTFLAGS, $env:MARSLIGHT_CONFIG_DIR, $env:MARSLIGHT_PACKAGE = $saved
    Pop-Location
    if (Test-Path $work) { Remove-Item $work -Recurse -Force }
}
