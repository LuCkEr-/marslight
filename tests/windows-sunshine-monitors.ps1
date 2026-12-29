#requires -Version 7.4
# Disposable fixtures. Start-Process is mocked so this never starts Sunshine.
$ErrorActionPreference = 'Stop'
$helper = Join-Path $PSScriptRoot '../packaging/windows/sunshine-monitors.ps1'
$temp = Join-Path ([IO.Path]::GetTempPath()) "Marslight monitors $([guid]::NewGuid())"
$source = Join-Path $temp 'Test installation'
$root = Join-Path $temp 'My profiles'
$options = @{ SunshineDir = $source; ProfileRoot = $root }
function Assert-MonitorCheck($Condition, $Message) {
    if (!$Condition) { throw $Message }
}
function Assert-MonitorError([scriptblock]$Run, [string]$Pattern) {
    try { & $Run } catch {
        if ($_.Exception.Message -match $Pattern) { return }
        throw
    }
    throw "Expected an error matching $Pattern"
}
$fixture = @{ Started = @(); Stopped = @(); Duplicate = $false }
function Start-Process($FilePath,$WorkingDirectory,$WindowStyle,[switch]$PassThru,$Environment) {
    Assert-MonitorCheck ($FilePath -eq "$WorkingDirectory/sunshine.exe" -and
        $WorkingDirectory.StartsWith("$temp\") -and $WindowStyle -eq 'Hidden' -and $PassThru) 'Unexpected process launch'
    Assert-MonitorCheck ($Environment.ProgramData -eq $WorkingDirectory) 'Shared driver preference rollback directory'
    $cfg = Get-Content -LiteralPath "$WorkingDirectory/config/sunshine.conf" -Raw | ConvertFrom-StringData
    $fixture.Started += $cfg.port
    [pscustomobject]@{ HasExited = $false; Port = $cfg.port }
}
function Stop-Process {
    param([Parameter(ValueFromPipeline)] $InputObject)
    process {
        if ($InputObject) { $fixture.Stopped += $InputObject.Port }
    }
}
function Invoke-WebRequest($Uri,$TimeoutSec,$MaximumRedirection,[switch]$NoProxy) {
    $port = ([uri]$Uri).Port
    $slot = 2 + [int](($port - 48089) / 100)
    $name = "$env:COMPUTERNAME [M$slot]"
    $id = if ($fixture.Duplicate) { 'same' } else { "unique-$slot" }
    $xml = "<root><hostname>$name</hostname><uniqueid>$id</uniqueid></root>"
    [pscustomobject]@{ Content = [Text.Encoding]::UTF8.GetBytes($xml) }
}
try {
    foreach ($sub in 'config','assets/web') {
        $null = [IO.Directory]::CreateDirectory((Join-Path $source $sub))
    }
    foreach ($file in 'sunshine.exe','zlib1.dll','assets/web/index.html','config/stock.key') {
        Set-Content -LiteralPath (Join-Path $source $file) -Value 'fake'
    }
    $conf = Join-Path $source 'config/sunshine.conf'
    Set-Content -LiteralPath $conf -Value "port = 47989"
    $screens = foreach ($n in 1..5) {
        [pscustomobject]@{
            device_id = [guid]::NewGuid().ToString('B')
            display_name = "\\.\DISPLAY$n"
            friendly_name = "TV $n"
            info = if ($n -lt 5) { @{ primary = ($n -eq 1) } }
        }
    }
    $log = Join-Path $source 'config/sunshine.log'
    $heading = '[stamp]: Info: Currently available display devices:'
    Set-Content -LiteralPath $log -Value @($heading,'[]',$heading,($screens | ConvertTo-Json -Depth 5),'[stamp] Further info')
    $available = @(& $helper List @options)
    Assert-MonitorCheck ($available.Count -eq 4 -and $available[0].Stock) 'Expected four active displays and stock on 1'
    $plan = @(& $helper Plan @options -DisplayId 3,2,$screens[3].device_id)
    Assert-MonitorCheck (($plan.Port -join ',') -eq '48089,48189,48289') 'Unexpected port families'
    Assert-MonitorCheck ($plan[0].PinPage -eq 'https://localhost:48090/pin') 'Wrong local PIN page'
    Assert-MonitorCheck (!(Test-Path -LiteralPath $root)) 'Planning changed the filesystem'
    Set-Content -LiteralPath $conf -Value "port = 46300"
    $custom = @(& $helper Plan @options -DisplayId 2,3)
    Assert-MonitorCheck (($custom.Port -join ',') -eq '46400,46500') 'Ignored custom stock port'
    Assert-MonitorError { & $helper Plan @options -DisplayId 2,3 -FirstPort 65500 } 'port'
    Set-Content -LiteralPath $conf -Value "port = 47989"
    Assert-MonitorError { & $helper Configure @options -DisplayId 1 } 'stock'
    Assert-MonitorError { & $helper Configure @options -DisplayId 2,$screens[1].device_id } 'same|duplicate'
    Assert-MonitorError { & $helper Configure @options -DisplayId 5 } 'active'
    Assert-MonitorError { & $helper Configure @options -DisplayId 2,3,4,5 } 'three|3'
    Assert-MonitorError { & $helper Plan @options -DisplayId 2 -FirstPort 47990 } 'overlap'
    Assert-MonitorError { & $helper Plan @options -DisplayId "2`nport = 47989" } 'active|invalid'
    Assert-MonitorCheck (!(Test-Path -LiteralPath $root)) 'Failed validation wrote files'

    $foreign = Join-Path $root $screens[1].device_id
    $null = [IO.Directory]::CreateDirectory($foreign)
    Set-Content -LiteralPath "$foreign/important" -Value 'unmanaged'
    Assert-MonitorError { & $helper Configure @options -DisplayId 2 } 'unmanaged'
    Assert-MonitorCheck ((Get-Content -LiteralPath "$foreign/important") -eq 'unmanaged') 'Overwrote pre-existing profile'
    Remove-Item -LiteralPath "$foreign/important"
    [IO.Directory]::Delete($foreign)

    $configured = @(& $helper Configure @options -DisplayId 3,2,4)
    Assert-MonitorCheck ($configured.Count -eq 3) 'Expected three extra profiles'
    foreach ($i in 0..2) {
        $item = $configured[$i]
        $dir = $item.Directory
        $id = $screens[@(2,1,3)[$i]].device_id
        $cfg = Get-Content -LiteralPath "$dir/config/sunshine.conf"
        Assert-MonitorCheck ($cfg -contains "output_name = $id") 'Wrong display order'
        Assert-MonitorCheck ($cfg -contains "sunshine_name = $env:COMPUTERNAME [M$($i+2)]") 'Wrong host name'
        Assert-MonitorCheck ($cfg -contains "port = $($plan[$i].Port)") 'Unexpected base port'
        Assert-MonitorCheck (!(Test-Path -LiteralPath "$dir/config/stock.key")) 'Copied stock credentials'
        Assert-MonitorCheck (Test-Path -LiteralPath "$dir/assets/web/index.html") 'No local setup UI'
        foreach ($setting in 'stream_audio = disabled','origin_web_ui_allowed = pc','upnp = disabled',
                 'dd_configuration_option = verify_only','nvenc_opengl_vulkan_on_dxgi = disabled') {
            Assert-MonitorCheck ($cfg -contains $setting) "Missing $setting"
        }
        $apps = (Get-Content -Raw -LiteralPath "$dir/config/apps.json" | ConvertFrom-Json).apps
        Assert-MonitorCheck ($apps.Count -eq 1 -and $apps[0].name -eq 'Desktop' -and !$apps[0].cmd) 'Non-desktop app'
        Set-Content -LiteralPath "$dir/config/state.json" -Value "keep $id"
    }
    # Mock both starting and serverinfo. The preflight does bind and close
    # the test ports, but never listens, transmits or launches any process.
    $null = & $helper Start @options
    Assert-MonitorCheck (($fixture.Started -join ',') -eq '48089,48189,48289') 'Missing processes'
    $fixture.Duplicate = $true
    Assert-MonitorError { & $helper Start @options } 'duplicate monitor identities'
    Assert-MonitorCheck (($fixture.Stopped -join ',') -eq '48089,48189') 'Partial launch was not rolled back'
    $fixture.Started = @()
    $new = @(& $helper Configure @options -DisplayId 2 -FirstPort 49589)
    Assert-MonitorCheck ($new[0].Port -eq 49589) 'FirstPort ignored'
    Assert-MonitorCheck ((Get-Content -LiteralPath "$($new[0].Directory)/config/state.json") -eq "keep $($screens[1].device_id)") 'Lost or swapped pairing'
    $status = @(& $helper Status @options)
    Assert-MonitorCheck ($status.Count -eq 1 -and !$status[0].Running -and $status[0].Address -eq "${env:COMPUTERNAME}:49589") 'Expected one stopped monitor with endpoint details'
    $null = & $helper Stop @options
    Set-Content -LiteralPath $conf -Value "output_name = $($screens[1].device_id)"
    Assert-MonitorError { & $helper Start @options } 'stock'
    Set-Content -LiteralPath $conf -Value "port = 47989"
    Add-Content -LiteralPath "$($new[0].Directory)/config/sunshine.conf" -Value 'port = 47989'
    Assert-MonitorError { & $helper Start @options } 'modified|changed|configuration'
    Assert-MonitorCheck (!$fixture.Started.Count) 'Started despite stale configuration'
    $private = @{ SunshineDir = $source; ProfileRoot = "$temp/local-test"; LocalOnly = $true }
    $loop = & $helper Configure @private -DisplayId 2
    Assert-MonitorCheck ($loop.Address -eq '127.0.0.1:48089') 'LocalOnly advertised a network address'
    $localConfig = Get-Content -LiteralPath "$($loop.Directory)/config/sunshine.conf"
    foreach ($setting in 'bind_address = 127.0.0.1','mouse = disabled','keyboard = disabled',
        'controller = disabled','native_pen_touch = disabled') {
        Assert-MonitorCheck ($localConfig -contains $setting) "LocalOnly missing $setting"
    }
    Assert-MonitorError { & $helper Start -ProfileRoot $root -SunshineDir $source -LocalOnly } 'LocalOnly'
    Assert-MonitorError { & $helper Start -ProfileRoot $private.ProfileRoot -SunshineDir $source } 'LocalOnly'
    $null = & $helper Start @private
    Assert-MonitorCheck (($fixture.Started -join ',') -eq '48089') 'Did not launch private instance'
    Assert-MonitorCheck ((Get-Content -LiteralPath $conf) -eq 'port = 47989') 'Changed stock config'
    'Windows Sunshine monitor profile checks passed'
} finally {
    if ($temp -eq (Resolve-Path -LiteralPath $temp).Path -and (Split-Path $temp -Leaf) -like 'Marslight monitors *') {
        Remove-Item -LiteralPath $temp -Force -Recurse
    }
}
