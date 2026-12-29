#requires -Version 7.4
<#
.SYNOPSIS
Run one independent Sunshine desktop per extra active Windows display.
.DESCRIPTION
Run as the signed-in desktop user. List reads the stock Sunshine startup
log. After rearranging displays, refresh that log by restarting Sunshine.
Plan previews the exact selection. Configure copies the installed runtime,
excluding its config and identities, to a private per-display directory.
Run Configure again after updating Sunshine. Pair each endpoint separately
via its local PinPage. Disconnect its stream before Stop.
.PARAMETER LocalOnly
Use a separate set of loopback test profiles with all input disabled.
Pass the same switch to Configure, Start, Status and Stop.
.PARAMETER FirstPort
Defaults to stock Sunshine's port plus 100. Override only if necessary,
then add the displayed addresses manually in Marslight.
.EXAMPLE
./sunshine-monitors.ps1 List
./sunshine-monitors.ps1 Plan -DisplayId 5,6
./sunshine-monitors.ps1 Configure -DisplayId 5,6
./sunshine-monitors.ps1 Start
./sunshine-monitors.ps1 Status
./sunshine-monitors.ps1 Stop
#>
[CmdletBinding()]
param(
    [Parameter(Position=0)]
    [ValidateSet('List','Plan','Configure','Start','Stop','Status')]
    [string] $Action = 'List',
    [string[]] $DisplayId,
    [ValidateRange(1029,65514)] [int] $FirstPort,
    [switch] $LocalOnly,
    [string] $SunshineDir = "$env:ProgramFiles\Sunshine",
    [string] $ProfileRoot = "$env:LOCALAPPDATA\Marslight\Sunshine"
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This helper requires Windows.' }
if ($Action -notin 'Plan','Configure' -and ($DisplayId -or $PSBoundParameters.ContainsKey('FirstPort'))) {
    throw 'Select displays and ports using Plan or Configure.'
}
if ($LocalOnly -and !$PSBoundParameters.ContainsKey('ProfileRoot')) { $ProfileRoot += '-loopback' }
$ProfileRoot = [IO.Path]::GetFullPath($ProfileRoot)
$SunshineDir = [IO.Path]::GetFullPath($SunshineDir)
$manifest = Join-Path $ProfileRoot 'marslight-monitors.json'
$stock = Join-Path $SunshineDir 'config'
if ($ProfileRoot.StartsWith($SunshineDir.TrimEnd('\') + '\',[StringComparison]::OrdinalIgnoreCase) -or
    $ProfileRoot -eq $SunshineDir) { throw 'Keep the private profiles outside the stock installation.' }

function Get-MonitorList {
    $log = Join-Path $stock 'sunshine.log'
    if (!(Test-Path -LiteralPath $log)) { throw "Start the installed Sunshine first. Missing $log" }
    $text = [string](Get-Content -Raw -LiteralPath $log)
    $start = $text.LastIndexOf('Currently available display devices:')
    if ($start -lt 0 -or $text.Substring($start) -notmatch '(?ms)^Currently available display devices:\s*(\[.*?^\])') {
        throw "No display list in $log. Refresh the stock Sunshine startup log."
    }
    $active = @($Matches[1] | ConvertFrom-Json | Where-Object { $_.info -and $_.display_name })
    $selected = $null
    foreach ($line in Get-Content -LiteralPath "$stock/sunshine.conf") {
        if ($line -match '^\s*output_name\s*=\s*([^#]+)') { $selected = $Matches[1].Trim() }
    }
    foreach ($d in $active) {
        $id = ([guid]$d.device_id).ToString('B')
        $number = $d.display_name -replace '^.*DISPLAY',''
        $inUse = if ($selected) { $selected -in $id,$d.display_name } else { $d.info.primary }
        [pscustomobject]@{
            Display = $number; Name = $d.friendly_name; Stock = [bool]$inUse; DeviceId = $id
        }
    }
}

function New-MonitorEndpoint([string]$Id,[int]$Slot,[int]$Port) {
    $dir = Join-Path $ProfileRoot $Id
    [pscustomobject]@{
        Name = "$env:COMPUTERNAME [M$Slot]"
        DeviceId = $Id
        Port = $Port
        Address = if ($LocalOnly) { "127.0.0.1:$Port" } else { "${env:COMPUTERNAME}:$Port" }
        PinPage = "https://localhost:$($Port+1)/pin"
        Directory = $dir
    }
}

function Get-MonitorPlan([string[]]$Selection, [int]$BasePort) {
    if ($Selection.Count -notin 1..3) { throw 'Select one to three additional displays with -DisplayId.' }
    $stockPort = 47989
    foreach ($line in Get-Content -LiteralPath "$stock/sunshine.conf") {
        if ($line -match '^\s*port\s*=\s*(\d+)') { $stockPort = [int]$Matches[1] }
    }
    if (!$BasePort) { $BasePort = $stockPort + 100 }
    if ($BasePort -lt 1029 -or $BasePort + 100*($Selection.Count-1) -gt 65514) {
        throw 'Invalid port range. Choose a lower -FirstPort.'
    }
    $available = @(Get-MonitorList)
    if (@($available | Where-Object Stock).Count -ne 1) {
        throw 'Cannot identify the stock Sunshine display. Check output_name and refresh the stock startup log.'
    }
    $used = @()
    foreach ($key in $Selection) {
        $match = @($available | Where-Object { $key -in $_.Display,$_.DeviceId })
        if ($match.Count -ne 1) { throw "Expected an active display from List. Received '$key'." }
        if ($match[0].Stock) { throw "Display $key is reserved for stock Sunshine." }
        $id = $match[0].DeviceId
        if ($id -in $used) { throw "Duplicate display $key." }
        $slot = 2 + $used.Count
        $port = $BasePort + 100 * $used.Count
        if ([Math]::Abs($port - $stockPort) -le 26) { throw 'Port family overlaps stock Sunshine.' }
        $used += $id
        $entry = New-MonitorEndpoint $id $slot $port
        $entry | Add-Member -NotePropertyName Display -NotePropertyValue $match[0].Display -PassThru
    }
}

function Get-MonitorConfiguration($Item) {
    # Sunshine resolves these paths against <directory of sunshine.exe>/config.
    # Keep one audio stream per PC. Avoid global display and driver changes.
    $config = @"
sunshine_name = $($Item.Name)
port = $($Item.Port)
output_name = $($Item.DeviceId)
dd_configuration_option = verify_only
dd_resolution_option = disabled
dd_refresh_rate_option = disabled
dd_hdr_option = disabled
nvenc_opengl_vulkan_on_dxgi = disabled
stream_audio = disabled
install_steam_audio_drivers = disabled
system_tray = disabled
upnp = disabled
address_family = ipv4
origin_web_ui_allowed = pc
file_apps = apps.json
file_state = state.json
credentials_file = state.json
cert = credentials/host.crt
pkey = credentials/host.key
log_path = sunshine.log
"@
    if ($LocalOnly) {
        $config += "`nbind_address = 127.0.0.1`nkeyboard = disabled`nmouse = disabled`ncontroller = disabled`nnative_pen_touch = disabled"
    }
    $config
}
$apps = '{"env":{},"apps":[{"name":"Desktop","image-path":"desktop.png"}]}'

function Get-MonitorProcess($Directory) {
    $path = Join-Path $Directory 'sunshine.exe'
    Get-Process -Name sunshine -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path }
}

function Assert-MonitorProfile($Item) {
    $dir = $Item.Directory
    $tag = Join-Path $dir 'marslight-device.txt'
    if (!(Test-Path -LiteralPath $tag) -or (Get-Content -LiteralPath $tag -Raw).Trim() -ne $Item.DeviceId) {
        throw "Refusing to modify an unmanaged directory at $dir."
    }
    foreach ($path in $dir,"$dir/config","$dir/assets") {
        if ((Test-Path -LiteralPath $path) -and (Get-Item -LiteralPath $path).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw "Unexpected directory link at $path."
        }
    }
}

function Assert-MonitorPort([int]$Port, [string]$Protocol) {
    $type = if ($Protocol -eq 'TCP') { 'Stream' } else { 'Dgram' }
    $socket = [Net.Sockets.Socket]::new('InterNetwork', $type, $Protocol)
    try {
        $socket.ExclusiveAddressUse = $true
        $socket.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Any, $Port))
    } catch { throw "$Protocol port $Port is unavailable. Use Configure -FirstPort to select another range." }
    finally { $socket.Dispose() }
}

function Install-MonitorProfile($Item) {
    $dir = $Item.Directory
    $cfg = Join-Path $dir 'config'
    $null = [IO.Directory]::CreateDirectory($cfg)
    Set-Content -LiteralPath "$dir/marslight-device.txt" -Value $Item.DeviceId -Encoding utf8NoBOM
    Copy-Item -LiteralPath "$SunshineDir/sunshine.exe" -Destination $dir -Force
    Get-ChildItem -LiteralPath $SunshineDir -File -Filter '*.dll' | Copy-Item -Destination $dir -Force
    Copy-Item -LiteralPath "$SunshineDir/assets" -Destination $dir -Recurse -Force
    Set-Content -LiteralPath "$cfg/apps.json" -Value $apps -Encoding utf8NoBOM
    Set-Content -LiteralPath "$cfg/sunshine.conf" -Value (Get-MonitorConfiguration $Item) -Encoding utf8NoBOM
}

function Test-MonitorReady($Item,$Process) {
    $startup = [Diagnostics.Stopwatch]::StartNew()
    while (!$Process.HasExited -and $startup.Elapsed.TotalSeconds -lt 25) {
        try {
            $url = "http://127.0.0.1:$($Item.Port)/serverinfo"
            $reply = Invoke-WebRequest -Uri $url -TimeoutSec 1 -MaximumRedirection 0 -NoProxy
        } catch { # Sunshine probes capture devices before opening the HTTP port.
            Start-Sleep -Milliseconds 250
            continue
        }
        $body = $reply.Content
        if ($body -is [byte[]]) { $body = [Text.Encoding]::UTF8.GetString($body) }
        $server = ([xml]$body).root
        if ($server.hostname -eq $Item.Name -and $server.uniqueid) { return $server.uniqueid }
        break
    }
    throw "Failed to verify $($Item.Name). Check $($Item.Directory)\config\sunshine.log."
}

if ($Action -eq 'List') { Get-MonitorList; return }
if ($Action -eq 'Plan') { Get-MonitorPlan $DisplayId $FirstPort; return }
if (Test-Path -LiteralPath $manifest) {
    $saved = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
    if ([bool]$saved.LocalOnly -ne $LocalOnly.IsPresent) { throw 'Use the same -LocalOnly mode as Configure or choose a separate profile root.' }
    if ($saved.DeviceIds.Count -notin 1..3) { throw "Invalid profile list in $manifest." }
    # Never trust a saved path or a reused PID to stop a process.
    $slot = 2
    $previous = foreach ($device in $saved.DeviceIds) {
        $entry = New-MonitorEndpoint ([guid]$device).ToString('B') $slot ($saved.FirstPort + ($slot-2)*100)
        if (Test-Path -LiteralPath $entry.Directory) { Assert-MonitorProfile $entry }
        $entry | Add-Member -NotePropertyName Running -NotePropertyValue ([bool](Get-MonitorProcess $entry.Directory)) -PassThru
        $slot++
    }
} elseif ($Action -ne 'Configure') { throw 'Run Configure with -DisplayId first.' }
if ($Action -eq 'Status') { $previous; return }
if ($Action -eq 'Stop') {
    foreach ($item in $previous) { Get-MonitorProcess $item.Directory | Stop-Process -ErrorAction Stop }
    return
}
if ($previous.Running -contains $true) { throw 'Use Stop before configuring or starting additional Sunshine instances.' }
if ($Action -eq 'Configure') {
    $plan = @(Get-MonitorPlan $DisplayId $FirstPort)
    foreach ($item in $plan) {
        if (Test-Path -LiteralPath $item.Directory) { Assert-MonitorProfile $item }
        if (Get-MonitorProcess $item.Directory) { throw 'The target monitor is already running.' }
    }
    foreach ($item in $plan) { Install-MonitorProfile $item }
    @{ DeviceIds = @($plan.DeviceId); FirstPort = $plan[0].Port; LocalOnly = $LocalOnly.IsPresent } | ConvertTo-Json |
        Set-Content -LiteralPath $manifest -Encoding utf8NoBOM
    $plan
    return
}

$plan = @(Get-MonitorPlan $saved.DeviceIds $saved.FirstPort)
$stockHash = (Get-FileHash -LiteralPath "$SunshineDir/sunshine.exe").Hash
foreach ($item in $plan) {
    $dir = $item.Directory
    if ((Get-FileHash -LiteralPath "$dir/sunshine.exe").Hash -ne $stockHash -or
        (Get-Content -Raw -LiteralPath "$dir/config/sunshine.conf").Trim() -cne (Get-MonitorConfiguration $item) -or
        (Get-Content -Raw -LiteralPath "$dir/config/apps.json").Trim() -cne $apps) {
        throw "Runtime or configuration changed for $($item.Name). Run Configure again."
    }
    foreach ($offset in -5,0,1,21) { Assert-MonitorPort ($item.Port+$offset) TCP }
    foreach ($offset in 9,10,11,13,21) { Assert-MonitorPort ($item.Port+$offset) UDP }
}
$started = @()
$ids = @()
try {
    foreach ($item in $plan) {
        # Sunshine uses %ProgramData%/Sunshine/nvprefs_undo.json even for
        # custom config files. Give only this child a private rollback path.
        $child = Start-Process -FilePath "$($item.Directory)/sunshine.exe" -WorkingDirectory $item.Directory `
            -Environment @{ ProgramData = $item.Directory } -WindowStyle Hidden -PassThru
        $started += $child
        $uid = Test-MonitorReady $item $child
        if ($uid -in $ids) { throw 'Sunshine returned duplicate monitor identities.' }
        $ids += $uid
    }
} catch {
    $started | Where-Object { !$_.HasExited } | Stop-Process -ErrorAction SilentlyContinue
    throw
}
$plan
