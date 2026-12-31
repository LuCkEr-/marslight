#requires -Version 7.4

<#
.SYNOPSIS
Update real packages of Marslight from one version to the next.
.EXAMPLE
./tests/update-windows.ps1
.EXAMPLE
./tests/private-desktop.ps1 ./tests/update-windows.ps1 target/update-test/packages

Repeats the test with the packages of the last run.
.DESCRIPTION
Builds this version and a newer one with a key of its own, in a copy of the
tree, and offers the newer one on a server on loopback. Copies from the setup
program and from the zip then update themselves: on the command line, when
their window closes and with "Restart to update". The packages need the same
tools as packaging/windows/package.ps1, and Python 3.12. They are built without
the slow optimizations and stay in target/update-test for the next run.

The windows are on a desktop that is not on the screen, and they do not look for
computers on the network. For that, Windows would add rules to its firewall that
stay. Files go to a temporary folder. The Start menu and the installed apps are
the real ones, so this stops if Marslight is installed here, and it removes
everything again.
.PARAMETER Packages
The folder with the finished packages of an earlier run. Nothing is built then,
and the windows open where the script runs. private-desktop.ps1 keeps them off
the screen.
#>
[CmdletBinding()]
param([string] $Packages)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows) { throw 'This script requires Windows.' }
$repo = (Resolve-Path "$PSScriptRoot/..").Path
$git = Join-Path (git --exec-path) '../..'

function Find-Python {
    $PSNativeCommandUseErrorActionPreference = $false
    foreach ($command in @('python'), @('python3'), @('py', '-3')) {
        if (!(Get-Command $command[0] -ErrorAction Ignore)) { continue }
        $found = & $command[0] @($command | Select-Object -Skip 1) -c 'import sys; print(sys.executable if sys.version_info >= (3, 12) else "")' 2>$null
        if ($found) { return $found }
    }
    throw 'Python 3.12 or newer is missing.'
}

# Cargo looks at the time of a file. A file keeps its old one unless it differs,
# so that the next build is short, and gets a new one if it does.
function Copy-Tree([string] $From, [string] $To) {
    $files = git -C $From ls-files --cached --others --exclude-standard | Where-Object { Test-Path "$From/$_" -PathType Leaf }
    foreach ($file in $files) {
        $contents = [IO.File]::ReadAllBytes("$From/$file")
        $place = "$To/$file"
        if ((Test-Path $place) -and [Linq.Enumerable]::SequenceEqual($contents, [IO.File]::ReadAllBytes($place))) { continue }
        New-Item -ItemType Directory (Split-Path $place) -Force | Out-Null
        [IO.File]::WriteAllBytes($place, $contents)
    }
    $known = [Collections.Generic.HashSet[string]]::new([string[]] $files)
    foreach ($file in Get-ChildItem $To -Recurse -File -Force) {
        if (!$known.Contains([IO.Path]::GetRelativePath($To, $file.FullName).Replace('\', '/'))) { Remove-Item $file -Force }
    }
}

# A private key for tests, and its public half as the program expects it.
function New-Key([string] $File) {
    if (!(Test-Path $File)) { & "$git/bin/openssl.exe" genpkey -algorithm ed25519 -out $File }
    & "$git/bin/openssl.exe" pkey -in $File -pubout -outform DER -out "$File.der"
    $public = [Convert]::ToBase64String([IO.File]::ReadAllBytes("$File.der")[-32..-1])
    Set-Content "$File.pub" $public
    $public
}

# Both versions as packaging/windows/package.ps1 makes them, and the update
# information of the newer one: once as it should be, and once from a stranger.
function Build([string] $Work) {
    $python = Find-Python
    $names = 'CARGO_TARGET_DIR', 'CARGO_PROFILE_RELEASE_LTO', 'CARGO_PROFILE_RELEASE_CODEGEN_UNITS',
    'CARGO_PROFILE_RELEASE_OPT_LEVEL', 'MARSLIGHT_UPDATE_KEY', 'UPDATE_KEY', 'PATH'
    $saved = $names | ForEach-Object { [Environment]::GetEnvironmentVariable($_) }
    $tree, $packages = "$Work/tree", "$Work/packages"
    try {
        New-Item -ItemType Directory $tree -Force | Out-Null
        foreach ($old in $packages, "$Work/windows-release") {
            if (Test-Path $old) { Remove-Item $old -Recurse -Force }
        }
        New-Item -ItemType Directory "$packages/old", "$packages/new", "$packages/served" | Out-Null
        Copy-Tree $repo $tree
        # Another version of OpenSSL can be in front of the one from Git.
        $env:PATH = "$git\bin;$env:PATH"
        $env:CARGO_TARGET_DIR = $Work
        $env:CARGO_PROFILE_RELEASE_LTO = 'off'
        $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '256'
        $env:CARGO_PROFILE_RELEASE_OPT_LEVEL = '1'
        $env:MARSLIGHT_UPDATE_KEY = New-Key "$Work/key"
        New-Key "$Work/stranger" | Out-Null

        $old = & $python -B "$tree/packaging/release.py" check
        & "$tree/packaging/windows/package.ps1" | Out-Host
        Copy-Item "$Work/windows-release/marslight-$old-*" "$packages/old"

        $changelog = [IO.File]::ReadAllText("$tree/CHANGELOG.md")
        $heading = "## [Unreleased]`n"
        [IO.File]::WriteAllText("$tree/CHANGELOG.md", $changelog.Replace($heading, "$heading`n- An entry for this test.`n"))
        $major, $minor, $null = $old.Split('.')
        $new = & $python -B "$tree/packaging/release.py" prepare "$major.$([int] $minor + 1).0"
        & "$tree/packaging/windows/package.ps1" | Out-Host
        Copy-Item "$Work/windows-release/marslight-$new-*" "$packages/new"

        Copy-Item "$packages/new/*-setup.exe" "$packages/served"
        foreach ($signer in 'stranger', 'key') {
            $env:UPDATE_KEY = Get-Content "$Work/$signer" -Raw
            & $python -B "$tree/packaging/release.py" manifest "$packages/served" --kind windows --public-key "$Work/$signer.pub" | Out-Host
            Copy-Item "$packages/served/update.toml" "$packages/$signer.toml"
        }
        $packages
    }
    finally {
        for ($i = 0; $i -lt $names.Count; $i++) { [Environment]::SetEnvironmentVariable($names[$i], $saved[$i]) }
    }
}

if (!$Packages) {
    $target = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR ?? 'target', $repo)
    # Away from the packages that trust the real key.
    $Packages = Build (Join-Path $target 'update-test')
    & "$PSScriptRoot/private-desktop.ps1" $PSCommandPath $Packages
    return
}

$entry = 'HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall/{3A3D3B52-BBD1-4C8F-B4C0-F568BA150052}_is1'
$startMenu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Marslight.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Marslight.lnk'
$known = $entry, $startMenu, $desktop
$used = $known | Where-Object { Test-Path $_ }
if ($used) { throw "Marslight is installed here, and this test would replace it. It found $($used -join ', ')." }
$temp = Join-Path ([IO.Path]::GetTempPath()) "Marslight Prüfung 試験 $([Guid]::NewGuid())"
$Packages = (Resolve-Path $Packages).ProviderPath
$setups = @{}
$versions = @{}
foreach ($age in 'old', 'new') {
    $setups[$age] = (Get-Item "$Packages/$age/*-setup.exe").FullName
    $versions[$age] = (Get-Item $setups[$age]).VersionInfo.ProductVersion.Trim()
}
$download = Split-Path $setups.new -Leaf

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Marslight.QA {
    // Messages to one window. Nothing else gets them, whatever is in front.
    public static class MainWindow {
        delegate bool Visitor(IntPtr window, IntPtr unused);
        [StructLayout(LayoutKind.Sequential)]
        struct Rect { public int Left, Top, Right, Bottom; }
        [DllImport("user32")]
        static extern bool EnumWindows(Visitor visitor, IntPtr unused);
        [DllImport("user32")]
        static extern int GetWindowThreadProcessId(IntPtr window, out int process);
        [DllImport("user32")]
        static extern bool IsWindowVisible(IntPtr window);
        [DllImport("user32", CharSet = CharSet.Unicode)]
        static extern int GetWindowTextW(IntPtr window, StringBuilder text, int size);
        [DllImport("user32")]
        static extern bool GetClientRect(IntPtr window, out Rect area);
        [DllImport("user32")]
        static extern int GetDpiForWindow(IntPtr window);
        [DllImport("user32")]
        static extern bool PostMessageW(IntPtr window, int message, IntPtr first, IntPtr second);

        public static IntPtr Of(int process) {
            var found = IntPtr.Zero;
            var title = new StringBuilder(64);
            EnumWindows((window, unused) => {
                GetWindowThreadProcessId(window, out var owner);
                if (owner != process || !IsWindowVisible(window)) return true;
                GetWindowTextW(window, title, title.Capacity);
                if (title.ToString() == "Marslight") found = window;
                return found == IntPtr.Zero;
            }, IntPtr.Zero);
            return found;
        }

        public static void Close(IntPtr window) {
            const int WM_CLOSE = 0x10;
            PostMessageW(window, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
        }

        // Counted from the upper right corner, at a scale of 100 %.
        public static void Click(IntPtr window, int right, int top) {
            const int WM_LBUTTONDOWN = 0x201, WM_LBUTTONUP = 0x202, MK_LBUTTON = 1;
            GetClientRect(window, out var area);
            var dpi = GetDpiForWindow(window);
            var place = (IntPtr)((area.Right - right * dpi / 96) | (top * dpi / 96) << 16);
            PostMessageW(window, WM_LBUTTONDOWN, (IntPtr)MK_LBUTTON, place);
            PostMessageW(window, WM_LBUTTONUP, IntPtr.Zero, place);
        }
    }
}
'@

function Assert($Condition, [string] $Message) { if (!$Condition) { throw $Message } }
function Wait-Until([string] $What, [scriptblock] $Condition, [int] $Seconds = 60) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while (!($result = & $Condition)) {
        if ($clock.Elapsed.TotalSeconds -gt $Seconds) { throw "Waited $Seconds seconds in vain until $What" }
        Start-Sleep -Milliseconds 100
    }
    $result
}
function Get-Contents([string] $Folder) {
    foreach ($file in Get-ChildItem $Folder -Recurse -File) {
        "$([IO.Path]::GetRelativePath($Folder, $file.FullName)) $((Get-FileHash $file).Hash)"
    }
}
# Whether a copy consists of exactly the files of this version.
function Assert-Version([string] $Name, [string] $Age) {
    $files = Get-Contents "$temp\$Name" | Where-Object { $_ -notlike 'unins000.*' }
    $difference = Compare-Object $contents[$Age] @($files) | Out-String
    Assert (!$difference) "$Name is not the $Age version $($versions[$Age]):`n$difference"
}

# Every copy has a profile of its own, unless it is told to share one.
function Use-Profile([string] $Name) {
    $env:MARSLIGHT_CONFIG_DIR = "$temp\profiles\$Name"
    New-Item -ItemType Directory $env:MARSLIGHT_CONFIG_DIR -Force | Out-Null
}
function Get-Updates([string] $Name) { "$temp\profiles\$Name\cache\update" }
function Get-Log([string] $Name) { Get-Content "$temp\profiles\$Name\logs\marslight.log" -Raw -ErrorAction Ignore }
function Wait-Log([string] $Name, [string] $Text) {
    Wait-Until "the log of $Name has '$Text'" { "$(Get-Log $Name)".Contains($Text) } | Out-Null
}
function Get-Running([string] $Name) { Get-Process marslight -ErrorAction Ignore | Where-Object Path -EQ "$temp\$Name\marslight.exe" }

function Expand-Copy([string] $Name) {
    Copy-Item "$temp\old" "$temp\$Name" -Recurse
}
function Install-Old {
    $run = Start-Process $setups.old -PassThru -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART',
    "/DIR=`"$temp\installed`"", "/LOG=`"$temp\setup.log`""
    Assert ($run.ExitCode -eq 0) "The old setup program failed ($($run.ExitCode)):`n$(Get-Content "$temp\setup.log" -Raw)"
    Assert-Installed 'old'
}
function Assert-Installed([string] $Age) {
    Assert-Version 'installed' $Age
    $found = Get-ItemProperty $entry
    Assert ($found.DisplayVersion -eq $versions[$Age]) "The installed apps have version $($found.DisplayVersion) instead of $($versions[$Age])"
    Assert ($found.InstallLocation -eq "$temp\installed\") 'The entry in the installed apps leads to another folder'
    Assert (Test-Path $startMenu) 'The Start menu has lost Marslight'
    Assert (!(Test-Path $desktop)) 'There is a desktop icon that nobody asked for'
}

# What the command line does and says.
function Invoke-Update([string] $Name, [string[]] $Options, [int] $Expected, [string] $Text) {
    $PSNativeCommandUseErrorActionPreference = $false
    $output = & "$temp\$Name\marslight.exe" update @Options 2>&1 | Out-String
    Assert ($LASTEXITCODE -eq $Expected -and $output.Contains($Text)) "'update $Options' of $Name ended with $LASTEXITCODE and did not say '$Text' but:`n$output"
}
function Open-Copy([string] $Name) {
    $process = Start-Process "$temp\$Name\marslight.exe" -PassThru
    $null = $process.Handle # Without it, PowerShell does not learn the exit code.
    $process
}
function Get-Window($Process) {
    Wait-Until 'Marslight has a window' { $window = [Marslight.QA.MainWindow]::Of($Process.Id); if ($window -ne 0) { $window } }
}
function Wait-End($Process) {
    Assert $Process.WaitForExit(15000) 'Marslight did not close'
    Assert ($Process.ExitCode -eq 0) "Marslight ended with $($Process.ExitCode)"
}
function Close-Copy($Process) {
    $window = Get-Window $Process
    # Whoever searches the network listens on port 5353. A copy that the setup
    # program has started must know as well that it should not.
    $search = Get-NetUDPEndpoint -LocalPort 5353 -ErrorAction Ignore | Where-Object OwningProcess -EQ $Process.Id
    Assert (!$search) 'Marslight looked for computers on the network'
    [Marslight.QA.MainWindow]::Close($window)
    Wait-End $Process
}
# The main button of the bar above the page. It is the second from the right,
# and a message can be above it. Beside it there is nothing to click on.
function Click-Bar($Process, [switch] $AndStay) {
    $window = Get-Window $Process
    foreach ($try in 1..20) {
        foreach ($top in 24, 73) { [Marslight.QA.MainWindow]::Click($window, 94, $top) }
        if ($AndStay) { return }
        if ($Process.WaitForExit(1500)) { return Wait-End $Process }
    }
    throw 'Marslight did not restart'
}
# The download is in its place, and the window knows about it.
function Wait-Download([string] $ProfileName) {
    Wait-Until "$ProfileName has downloaded the new version" { Test-Path "$(Get-Updates $ProfileName)\$download" } | Out-Null
    Start-Sleep 1
}
# The setup program starts before Marslight or its command ends.
function Wait-Setup([string] $ProfileName) {
    $folder = Get-Updates $ProfileName
    Wait-Until 'the setup program has ended' { !(Get-Process ($download -replace '\.exe$') -ErrorAction Ignore | Where-Object Path -Like "$folder\*") } 100 | Out-Null
}
# The new version opens by itself and says so.
function Get-Reopened([string] $Name, [string] $Age, [string] $ProfileName = $Name) {
    $process = Wait-Until "$Name is open again" { Get-Running $Name }
    $null = $process.Handle
    Get-Window $process | Out-Null
    Wait-Log $ProfileName "Marslight $($versions[$Age]) on windows"
    $process
}
function Assert-Told([string] $ProfileName, [string] $News = 'Updated') {
    Wait-Log $ProfileName "Update: $News(Version([$($versions.new.Replace('.', ', '))]))"
}

function Set-Fault([string] $Kind) {
    $address = "$env:MARSLIGHT_UPDATE_URL/faults/$download"
    if ($Kind) { Invoke-RestMethod $address -Method Put -Body $Kind | Out-Null }
    else { Invoke-RestMethod $address -Method Delete | Out-Null }
}
function Step([string] $Text) { Write-Output "$($clock.Elapsed.ToString('mm\:ss')) $Text" }

$clock = [Diagnostics.Stopwatch]::StartNew()
$names = 'MARSLIGHT_CONFIG_DIR', 'MARSLIGHT_NO_DISCOVERY', 'MARSLIGHT_UPDATE_URL', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP'
$saved = $names | ForEach-Object { [Environment]::GetEnvironmentVariable($_) }
try {
    New-Item -ItemType Directory $temp, "$temp\served", "$temp\unpacked", "$temp\Local\Temp" | Out-Null
    # Whatever does not follow MARSLIGHT_CONFIG_DIR must not reach the real profile.
    $env:APPDATA, $env:LOCALAPPDATA = "$temp\Roaming", "$temp\Local"
    # An uninstaller leaves a copy of itself there.
    $env:TEMP = $env:TMP = "$temp\Local\Temp"
    $env:MARSLIGHT_NO_DISCOVERY = '1'
    $contents = @{}
    foreach ($age in 'old', 'new') {
        Expand-Archive "$Packages/$age/*.zip" "$temp\unpacked"
        Move-Item "$temp\unpacked\*" "$temp\$age"
        $contents[$age] = @(Get-Contents "$temp\$age")
    }
    Copy-Item "$Packages/served/*-setup.exe" "$temp\served"
    $server = Start-Process (Find-Python) -PassThru -NoNewWindow -RedirectStandardError "$temp\server.log" -ArgumentList '-B',
    "`"$PSScriptRoot\update_server.py`"", "`"$temp\served`"", '--port-file', "`"$temp\port`""
    $port = Wait-Until 'the server has started' { Get-Content "$temp\port" -ErrorAction Ignore }
    $env:MARSLIGHT_UPDATE_URL = "http://127.0.0.1:$port"

    Step 'The command line refuses what is not right'
    Expand-Copy 'command'
    Use-Profile 'command'
    Copy-Item "$Packages/stranger.toml" "$temp\served\update.toml"
    Invoke-Update 'command' @() 1 'does not come from the Marslight project'
    Copy-Item "$Packages/key.toml" "$temp\served\update.toml"
    Invoke-Update 'command' '--check' 0 "Marslight $($versions.new) is available. This is $($versions.old)."
    Set-Fault 'cut'
    Invoke-Update 'command' @() 1 'The download stopped.'
    Set-Fault 'damage'
    Invoke-Update 'command' @() 1 'The downloaded update is damaged'
    Set-Fault
    Assert (!(Get-ChildItem (Get-Updates 'command') | Where-Object Name -Like 'marslight*')) 'A bad download was kept'
    Rename-Item "$temp\command\marslight.exe" 'Marslight 1.exe'
    $output = & { $PSNativeCommandUseErrorActionPreference = $false; & "$temp\command\Marslight 1.exe" update 2>&1 | Out-String }
    Assert $output.Contains('Rename it to marslight.exe.') "A program with another name has to say why it stays old, not:`n$output"
    Rename-Item "$temp\command\Marslight 1.exe" 'marslight.exe'
    Assert-Version 'command' 'old'

    # They look for a new version after ten seconds, all at the same time.
    Step 'Copies from the zip update themselves'
    $open = @{}
    foreach ($name in 'closed', 'restarted', 'asked', 'changed', 'reopened', 'first') {
        Expand-Copy $name
        Use-Profile $name
        if ($name -eq 'asked') { Set-Content "$env:MARSLIGHT_CONFIG_DIR\config.toml" 'updates = "notify"' }
        # The setup program cannot write its log there. It has to do without.
        if ($name -eq 'restarted') { New-Item -ItemType Directory "$(Get-Updates $name)\setup.log" | Out-Null }
        $open[$name] = Open-Copy $name
    }

    Step 'on the command line'
    Use-Profile 'command'
    Invoke-Update 'command' @() 0 "Marslight $($versions.new) is being installed."
    Wait-Setup 'command'
    Assert-Version 'command' 'new'
    Invoke-Update 'command' @() 0 "Marslight $($versions.new) is up to date."

    Step 'when the window closes'
    Wait-Download 'closed'
    Close-Copy $open.closed
    Wait-Setup 'closed'
    Assert-Version 'closed' 'new'
    Assert (!(Get-Running 'closed')) 'Marslight came back although nobody asked for it'
    Use-Profile 'closed'
    $again = Open-Copy 'closed'
    Assert-Told 'closed'
    Close-Copy $again
    Assert (!(Test-Path "$(Get-Updates 'closed')\$download")) 'The setup program was not removed after its work'

    Step 'with "Restart to update"'
    Wait-Download 'restarted'
    Click-Bar $open.restarted
    $again = Get-Reopened 'restarted' 'new'
    Assert-Told 'restarted'
    Assert-Version 'restarted' 'new'
    Close-Copy $again

    Step 'with "Update", if they only tell about new versions'
    Wait-Until 'the new version was found' { Test-Path "$(Get-Updates 'asked')\update.toml" } | Out-Null
    Start-Sleep 1
    Assert (!(Test-Path "$(Get-Updates 'asked')\$download")) 'The new version was downloaded without being asked to'
    Click-Bar $open.asked
    $again = Get-Reopened 'asked' 'new'
    Assert-Told 'asked'
    Assert-Version 'asked' 'new'
    Close-Copy $again

    Step 'but not with a setup program that somebody has changed'
    Wait-Download 'changed'
    $file = "$(Get-Updates 'changed')\$download"
    $bytes = [IO.File]::ReadAllBytes($file)
    $bytes[-1] = $bytes[-1] -bxor 1
    [IO.File]::WriteAllBytes($file, $bytes)
    Click-Bar $open.changed
    $again = Get-Reopened 'changed' 'old'
    Wait-Log 'changed' 'The downloaded update is damaged'
    Assert-Told 'changed' 'Failed'
    Assert-Version 'changed' 'old'
    # It fetches a good one by itself.
    Wait-Until 'the setup program was downloaded again' { (Get-FileHash $file -ErrorAction Ignore).Hash -eq (Get-FileHash $setups.new).Hash } | Out-Null
    Start-Sleep 1
    Close-Copy $again
    Wait-Setup 'changed'
    Assert-Version 'changed' 'new'

    Step 'also if somebody opens them again before the setup program is done'
    Wait-Download 'reopened'
    Close-Copy $open.reopened
    Use-Profile 'reopened'
    $again = Open-Copy 'reopened'
    Get-Window $again | Out-Null
    # The setup program still waits for this copy, so the update has not failed.
    Start-Sleep 3
    Assert (!(Get-Log 'reopened').Contains('Failed(')) 'An update that was still waiting was called a failure'
    Click-Bar $again
    $again = Get-Reopened 'reopened' 'new'
    Assert-Told 'reopened'
    Assert-Version 'reopened' 'new'
    Close-Copy $again

    Step 'and not while another copy is open'
    Wait-Download 'first'
    Expand-Copy 'second'
    Use-Profile 'first'
    $second = Open-Copy 'second'
    Get-Window $second | Out-Null
    $refusal = 'Another copy of Marslight is open. Close it first.'
    Invoke-Update 'first' @() 1 $refusal
    Click-Bar $open.first -AndStay
    Wait-Log 'first' $refusal
    Close-Copy $open.first
    Wait-Setup 'first'
    Assert-Version 'first' 'old'
    Assert (!$second.HasExited) 'The other copy was closed'
    $open.first = Open-Copy 'first'
    Get-Window $open.first | Out-Null
    Close-Copy $second
    Wait-Setup 'first'
    Assert-Version 'second' 'old'
    # The package waits for the next chance.
    Start-Sleep 1
    Close-Copy $open.first
    Wait-Setup 'first'
    Assert-Version 'first' 'new'
    Assert (!($known | Where-Object { Test-Path $_ })) 'A copy from the zip was entered in Windows'

    Step 'The installed copy updates itself on the command line'
    Install-Old
    Use-Profile 'installed-command'
    Invoke-Update 'installed' '--check' 0 "Marslight $($versions.new) is available."
    Assert-Installed 'old'
    Invoke-Update 'installed' @() 0 "Marslight $($versions.new) is being installed."
    Wait-Setup 'installed-command'
    Assert-Installed 'new'

    Step 'when the window closes'
    Install-Old
    Use-Profile 'installed-closed'
    $installed = Open-Copy 'installed'
    Wait-Download 'installed-closed'
    Close-Copy $installed
    Wait-Setup 'installed-closed'
    Assert-Installed 'new'

    Step 'with "Restart to update"'
    Install-Old
    Use-Profile 'installed-restarted'
    $installed = Open-Copy 'installed'
    Wait-Download 'installed-restarted'
    Click-Bar $installed
    $again = Get-Reopened 'installed' 'new' 'installed-restarted'
    Assert-Told 'installed-restarted'
    Assert-Installed 'new'
    Close-Copy $again

    Step 'The new version can be uninstalled'
    Start-Process "$temp\installed\unins000.exe" -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    # It is a copy of the uninstaller that deletes the last files.
    Wait-Until 'the installed files are gone' { !(Test-Path "$temp\installed") } | Out-Null
    Assert (!($known | Where-Object { Test-Path $_ })) 'Marslight is still known to Windows'
    Step 'Windows update checks passed'
}
catch {
    # The folder is gone afterwards.
    foreach ($log in Get-ChildItem "$temp\server.log", "$temp\profiles\*\logs\*", "$temp\profiles\*\cache\update\setup.log" -File -ErrorAction Ignore) {
        Write-Output "--- $([IO.Path]::GetRelativePath($temp, $log.FullName))" (Get-Content $log -Tail 40)
    }
    throw
}
finally {
    Get-Process marslight*, unins000 -ErrorAction Ignore | Where-Object Path -Like "$temp\*" | ForEach-Object {
        $_.Kill($true)
        $_.WaitForExit()
    }
    if ($server) { $server | Stop-Process -PassThru | Wait-Process }
    # After a failure the entry and the shortcuts are still there.
    if (Test-Path "$temp\installed\unins000.exe") {
        Start-Process "$temp\installed\unins000.exe" -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
        Start-Sleep 1
    }
    for ($i = 0; $i -lt $names.Count; $i++) { [Environment]::SetEnvironmentVariable($names[$i], $saved[$i]) }
    # Not a reason to hide what went wrong before.
    if (Test-Path $temp) { Remove-Item $temp -Recurse -Force -ErrorAction Continue }
}
