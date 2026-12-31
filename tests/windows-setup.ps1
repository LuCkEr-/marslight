#requires -Version 7.4

<#
.SYNOPSIS
Install, update and uninstall Marslight with a finished setup program.
.EXAMPLE
./tests/windows-setup.ps1 (Get-Item target/windows-release/*-setup.exe)
.DESCRIPTION
Takes a good minute, because an update waits that long for a copy that stays
open. Marslight opens twice for a moment, with a damaged profile so that it
stays off the network. Files go to a temporary folder. The Start menu, the
desktop and the installed apps are the real ones, so this stops if Marslight is
installed here, and it removes everything again.
.PARAMETER Setup
Installs the first version.
.PARAMETER Newer
Updates it. Without this, the same version is installed again.
#>
[CmdletBinding()]
param([Parameter(Mandatory)] [string] $Setup, [string] $Newer = $Setup)
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This script requires Windows.' }
$Setup, $Newer = ($Setup, $Newer | Resolve-Path).ProviderPath

$entry = 'HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall/{3A3D3B52-BBD1-4C8F-B4C0-F568BA150052}_is1'
$startMenu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Marslight.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Marslight.lnk'
$used = $entry, $startMenu, $desktop | Where-Object { Test-Path $_ }
if ($used) { throw "Marslight is installed here, and this test would replace it. It found $($used -join ', ')." }
$temp = Join-Path ([IO.Path]::GetTempPath()) "Marslight Prüfung 試験 $([Guid]::NewGuid())"

function Assert($Condition, [string] $Message) { if (!$Condition) { throw $Message } }
function Get-Version([string] $File) { (Get-Item $File).VersionInfo.ProductVersion.Trim() }
# WScript.Shell would lose the letters of this folder name.
function Get-Target([string] $Shortcut) {
    $folder = (New-Object -ComObject Shell.Application).NameSpace((Split-Path $Shortcut))
    $folder.ParseName((Split-Path $Shortcut -Leaf)).GetLink.Path
}
function Get-Contents([string] $Folder) {
    foreach ($file in Get-ChildItem $Folder -Recurse -File) {
        "$([IO.Path]::GetRelativePath($Folder, $file.FullName)) $((Get-FileHash $file).Hash)"
    }
}
# Nobody can write to the file of an open program. To the setup program this is the same.
function Lock([string] $File) { [IO.File]::Open($File, 'Open', 'Read', 'Read') }

# Every folder has a profile and a log of its own, so that two can be used at a time.
function Start-Hidden([string] $Program, [string] $Name, [string[]] $Arguments, [string] $Log = $Name) {
    $process = Start-Process $Program -PassThru -Environment @{
        MARSLIGHT_CONFIG_DIR = "$temp\profiles\$Name"; MARSLIGHT_NO_DISCOVERY = '1'
        APPDATA = "$temp\Roaming"; LOCALAPPDATA = "$temp\Local"
        # An uninstaller leaves a copy of itself there.
        TEMP = "$temp\Local\Temp"; TMP = "$temp\Local\Temp"
    } -ArgumentList ($Arguments + '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$temp\$Log.log`"")
    $null = $process.Handle # Without it, PowerShell does not learn the exit code.
    $process
}
function Start-Setup([string] $Program, [string] $Name, [string[]] $Arguments, [string] $Log = $Name) {
    if (!(Test-Path "$temp\profiles\$Name")) {
        New-Item -ItemType Directory "$temp\profiles\$Name" | Out-Null
        Set-Content "$temp\profiles\$Name\config.toml" 'damaged'
    }
    Start-Hidden $Program $Name (@('/SP-', "/DIR=`"$temp\$Name`"") + $Arguments) $Log
}
function Wait-Setup($Process, [string] $Name, [int] $Expected = 0) {
    $ended = $Process.WaitForExit(100000)
    if (!$ended -or $Process.ExitCode -ne $Expected) {
        throw "$Name ended with $($Process.ExitCode) instead of ${Expected}:`n$(Get-Content "$temp\$Name.log" -Raw)"
    }
}
function Invoke-Setup([string] $Program, [string] $Name, [string[]] $Arguments, [int] $Expected = 0) {
    Wait-Setup (Start-Setup $Program $Name $Arguments) $Name $Expected
}
function Wait-Removal($Process) {
    Wait-Setup $Process 'uninstall'
    # It is a copy of the uninstaller that deletes the last files.
    foreach ($try in 1..50) { if (Test-Path "$temp\installed\unins*") { Start-Sleep -Milliseconds 200 } }
}
function Get-Running([string] $Name) { Get-Process marslight -ErrorAction Ignore | Where-Object Path -EQ "$temp\$Name\marslight.exe" }
# The first line of its log is there before the window, also without a graphics card.
function Assert-Relaunched([string] $Name) {
    $line = "Marslight $(Get-Version "$temp\$Name\marslight.exe") on windows"
    $log = "$temp\profiles\$Name\logs\marslight.log"
    foreach ($try in 1..50) {
        $started = (Test-Path $log) -and (Select-String -Path $log -Pattern $line -SimpleMatch -Quiet)
        if ($started) { break }
        Start-Sleep -Milliseconds 200
    }
    Assert $started "$Name was not started again"
    Get-Running $Name | Stop-Process -PassThru | Wait-Process
}
function Assert-Installed([string] $Version) {
    $found = Get-ItemProperty $entry
    Assert ($found.DisplayName -eq 'Marslight') 'The entry in the installed apps has the wrong name'
    Assert ($found.DisplayVersion -eq $Version) 'The entry in the installed apps has the wrong version'
    Assert ($found.InstallLocation -eq "$temp\installed\") 'The entry in the installed apps leads to another folder'
    Assert ((Get-Version "$temp\installed\marslight.exe") -eq $Version) 'The installed program has the wrong version'
    Assert ((Get-ChildItem "$temp\installed\unins*").Count -eq 2) 'Expected one uninstaller with its data'
    Assert ((Get-Target $startMenu) -eq "$temp\installed\marslight.exe") 'The Start menu leads to another program'
}

$locks = @()
try {
    New-Item -ItemType Directory "$temp\Local\Temp" | Out-Null
    $old, $new = (Get-Version $Setup), (Get-Version $Newer)

    # Without the uninstaller and the shortcuts, this is what the zip has.
    Invoke-Setup $Setup 'copy' '/update=portable'
    Assert (!(Test-Path "$temp\copy\unins*")) 'A copy from the zip got an uninstaller'
    Assert (!(Test-Path $entry) -and !(Test-Path $startMenu)) 'A copy from the zip was entered in Windows'
    $env:MARSLIGHT_CONFIG_DIR, $saved = "$temp\profiles\list", $env:MARSLIGHT_CONFIG_DIR
    try { $list = & "$temp\copy\marslight.exe" list | Out-String } finally { $env:MARSLIGHT_CONFIG_DIR = $saved }
    Assert ($list.Trim() -eq 'No saved hosts.') "The program did not start: $list"

    # Somebody took only the program out of the zip, to a folder with files of their own.
    $mine = "$temp\alone\LICENSE", "$temp\alone\docs\usage.md"
    New-Item -ItemType Directory "$temp\alone\docs" | Out-Null
    Copy-Item "$temp\copy\marslight.exe" "$temp\alone"
    Set-Content $mine 'mine'
    Invoke-Setup $Newer 'alone' '/update=portable'
    Assert ((Get-Version "$temp\alone\marslight.exe") -eq $new) 'A program without its documents was not updated'
    Assert (((Get-Content $mine) -join ' ') -eq 'mine mine') 'The update replaced files that are not from Marslight'
    Assert ((Get-ChildItem "$temp\alone" -Recurse -File).Count -eq 3) 'The update put documents beside a program without them'

    # This one stays open. The update gives up after a minute, so look at it last.
    Copy-Item "$temp\copy" "$temp\open" -Recurse
    $untouched = Get-Contents "$temp\open"
    $locks += Lock "$temp\open\marslight.exe"
    $waiting = Start-Setup $Newer 'open' '/update=portable', '/relaunch=1'

    # Setup must not write the program if something before it fails.
    $program = (Get-FileHash "$temp\copy\marslight.exe").Hash
    $lock = Lock "$temp\copy\LICENSE"
    $locks += $lock
    Invoke-Setup $Newer 'copy' '/update=portable' -Expected 5
    $lock.Dispose()
    Assert ((Get-FileHash "$temp\copy\marslight.exe").Hash -eq $program) 'A failed update replaced the program'
    # A setup program that breaks off inside marslight.exe stands for a full disk.
    $bytes = [IO.File]::ReadAllBytes($Newer)
    $bytes[$bytes.Length * 3 / 4] = $bytes[$bytes.Length * 3 / 4] -bxor 255
    [IO.File]::WriteAllBytes("$temp\damaged.exe", $bytes)
    Invoke-Setup "$temp\damaged.exe" 'copy' '/update=portable' -Expected 5
    Assert ((Get-FileHash "$temp\copy\marslight.exe").Hash -eq $program) 'A damaged update replaced the program'
    Assert (!(Get-ChildItem "$temp\copy" -Recurse -Filter '*.tmp')) 'A failed update left files behind'
    Invoke-Setup $Newer 'copy' '/update=portable'
    Assert ((Get-Version "$temp\copy\marslight.exe") -eq $new) 'The update did not work after a failed one'
    Assert (!(Test-Path "$temp\profiles\copy\logs")) 'Marslight was started without being asked to'

    # Somebody updates Marslight again while an earlier update still waits for it.
    $lock = Lock "$temp\copy\marslight.exe"
    $locks += $lock
    $first = Start-Setup $Setup 'copy' '/update=portable'
    Start-Sleep 2
    $second = Start-Setup $Newer 'copy' '/update=portable' 'second'
    Start-Sleep 2
    $lock.Dispose()
    Wait-Setup $first 'copy'
    Wait-Setup $second 'second'
    # Every line begins with the date and the time.
    $ended = (Get-Content "$temp\copy.log" -Tail 1).Substring(0, 23)
    $began = (Select-String 'Starting the installation process' "$temp\second.log").Line.Substring(0, 23)
    Assert ($began -gt $ended) "Two updates of one folder ran at the same time. One ended at $ended, the other began at $began"
    Assert ((Get-Version "$temp\copy\marslight.exe") -eq $new) 'The second of two updates was lost'

    Invoke-Setup $Setup 'installed' '/TASKS=desktopicon'
    Assert-Installed $old
    Assert ((Get-Target $desktop) -eq "$temp\installed\marslight.exe") 'The desktop icon leads to another program'

    # Somebody copied the installed folder, uninstaller included.
    Copy-Item "$temp\installed" "$temp\moved" -Recurse
    Invoke-Setup $Newer 'moved' '/update=installed'
    Assert ((Get-Version "$temp\moved\marslight.exe") -eq $new) 'The copied folder was not updated'
    Assert-Installed $old

    # The old program is still closing when the setup program starts.
    Remove-Item $desktop
    $lock = Lock "$temp\installed\marslight.exe"
    $locks += $lock
    $update = Start-Setup $Newer 'installed' '/update=installed', '/relaunch=1'
    Start-Sleep 3
    Assert (!$update.HasExited) 'The update did not wait for the program'
    $lock.Dispose()
    Wait-Setup $update 'installed'
    Assert-Relaunched 'installed'
    Assert-Installed $new
    Assert (!(Test-Path $desktop)) 'The update brought back a deleted desktop icon'
    Invoke-Setup $Newer 'installed'
    Assert (Test-Path $desktop) 'A new installation forgot the choice of a desktop icon'

    # Somebody uninstalls while an update is at work. A locked file holds it up for four seconds.
    $lock = Lock "$temp\installed\LICENSE"
    $locks += $lock
    $update = Start-Setup $Newer 'installed' '/update=installed'
    while (!$update.HasExited -and !(Select-String 'Retrying' "$temp\installed.log" -Quiet)) { Start-Sleep -Milliseconds 100 }
    $removal = Start-Hidden "$temp\installed\unins000.exe" 'uninstall'
    Start-Sleep 1
    Assert ((Test-Path $startMenu) -or $update.HasExited) 'The uninstaller did not wait for the update'
    $lock.Dispose()
    Wait-Removal $removal
    Assert (!(Test-Path "$temp\installed")) 'An update that was at work left files behind'
    Invoke-Setup $Newer 'installed'

    New-Item -ItemType Directory "$temp\Roaming\marslight", "$temp\Local\marslight\library", "$temp\Local\marslight\update",
    "$temp\installed\portable" | Out-Null
    Set-Content "$temp\Local\marslight\update\update.toml", "$temp\Roaming\marslight\config.toml",
    "$temp\Local\marslight\library\cover", "$temp\installed\portable\config.toml" 'mine'
    $lock = Lock "$temp\installed\marslight.exe"
    $locks += $lock
    $removal = Start-Hidden "$temp\installed\unins000.exe" 'uninstall'
    Start-Sleep 3
    Assert (!$removal.HasExited -and (Test-Path $startMenu)) 'The uninstaller did not wait for the program'
    # Marslight closes, and that starts an update. It must not bring Marslight back.
    Remove-Item "$temp\profiles\installed\logs" -Recurse
    $update = Start-Setup $Newer 'installed' '/update=installed', '/relaunch=1'
    Start-Sleep 1
    $lock.Dispose()
    Wait-Setup $update 'installed' 7
    Wait-Removal $removal
    # On a slow disk the uninstaller is done before the update begins.
    Invoke-Setup $Newer 'installed' '/update=installed', '/relaunch=1' -Expected 7
    Assert (!($entry, $startMenu, $desktop | Where-Object { Test-Path $_ })) 'Marslight is still known to Windows'
    $left = Get-ChildItem "$temp\installed", "$temp\Roaming\marslight", "$temp\Local\marslight" -Recurse -File
    Assert (($left.Name -join ' ') -eq 'config.toml config.toml cover') "Expected only the profiles and covers, found $left"
    Assert (!(Test-Path "$temp\Local\marslight\update")) 'The update folder is still there'
    Assert (!(Test-Path "$temp\profiles\installed\logs")) 'Marslight was started again while it was uninstalled'

    Wait-Setup $waiting 'open' 7
    Assert (!(Compare-Object $untouched (Get-Contents "$temp\open"))) 'The update changed a program that was open'
    Assert-Relaunched 'open'
    'Windows setup checks passed'
}
finally {
    # An update that still waits would go on as soon as the program is free.
    $waiting, $first, $second, $update | Where-Object { $_ -and !$_.HasExited } | ForEach-Object { $_.Kill($true) }
    $locks | ForEach-Object { $_.Dispose() }
    Get-Process marslight -ErrorAction Ignore | Where-Object Path -Like "$temp\*" | Stop-Process -PassThru | Wait-Process
    # After a failure the entry and the shortcuts are still there.
    foreach ($uninstaller in Get-ChildItem "$temp\*\unins*.exe") {
        (Start-Hidden $uninstaller 'uninstall').WaitForExit()
        # Its copy deletes the last files.
        Get-Process _unins* | Where-Object Path -Like "$temp\*" | Wait-Process
    }
    # Not a reason to hide what went wrong before.
    if (Test-Path $temp) { Remove-Item $temp -Recurse -Force -ErrorAction Continue }
}
