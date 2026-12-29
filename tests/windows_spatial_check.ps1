<#
.SYNOPSIS
Check the live Windows player against tests/windows-spatial-hosts.sh in WSL.
.EXAMPLE
./tests/windows_spatial_check.ps1 -HostsPath /tmp/marslight-windows.12345678 -Positions 'right,left'
.EXAMPLE
./tests/windows_spatial_check.ps1 -InfoOnly -EndpointId $renderId -ExpectedChannels 8
.DESCRIPTION
Positions are listed in host number order. Use the same WSL distro as the
fixture. Omit EndpointId to check the default Windows render mix. An explicit
MMDevice ID selects that output only. ExpectedChannels requires the matching
speaker count and mask before the fixture sends any markers. InfoOnly uses
no WSL fixture and plays no sounds. No microphone or volume control is used.
#>
[CmdletBinding(DefaultParameterSetName = 'Measure')]
param(
    [Parameter(ParameterSetName = 'Measure', Mandatory)]
    [ValidatePattern('^/tmp/marslight-windows\.[a-zA-Z0-9]{8}$')] [string] $HostsPath,
    [Parameter(ParameterSetName = 'Measure', Mandatory)] [string] $Positions,
    [Parameter(ParameterSetName = 'Measure')] [ValidateRange(0,4)] [int] $Muted = 0,
    [Parameter(ParameterSetName = 'Measure')] [string] $Distribution = 'Ubuntu',
    [Parameter(ParameterSetName = 'Inspect', Mandatory)] [switch] $InfoOnly,
    [Parameter(ParameterSetName = 'Test', Mandatory)] [switch] $SelfTest,
    [Parameter(ParameterSetName = 'Inspect')] [Parameter(ParameterSetName = 'Measure')]
    [ValidateNotNullOrEmpty()] [ValidatePattern('\S')] [string] $EndpointId,
    [Parameter(ParameterSetName = 'Inspect')] [Parameter(ParameterSetName = 'Measure')]
    [ValidateSet('2','4','6','8')] [int] $ExpectedChannels
)
$ErrorActionPreference = 'Stop'
if ($SelfTest -or $InfoOnly) {
    & "$PSScriptRoot/windows_spatial_meter.ps1" @PSBoundParameters
    return
}
if (!$IsWindows) { throw 'Windows with PowerShell 7 is required.' }
$routes = @($Positions.Split(','))
if ($routes.Count -lt 2 -or $routes.Count -gt 4 -or $Muted -gt $routes.Count -or
    @($routes | Where-Object { $_ -cnotin @('left','right','front','rear','fl','fr','rl','rr','direct') }).Count) {
    throw 'Expected two to four routes and an optional muted host within that group.'
}

# Wait until the endpoint is open before starting the tones. Drain the meter
# output even if a fixture has already stopped or the marker process fails.
$start = [Diagnostics.ProcessStartInfo]::new((Get-Command pwsh -CommandType Application | Select-Object -First 1).Source)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardOutput = $true
foreach ($value in @('-NoProfile','-File',"$PSScriptRoot/windows_spatial_meter.ps1",'-DurationMs','5500',
                     '-Muted',"$Muted",'-Positions',$Positions)) {
    $start.ArgumentList.Add($value)
}
foreach ($key in @('EndpointId', 'ExpectedChannels')) {
    if ($PSBoundParameters.ContainsKey($key)) {
        $start.ArgumentList.Add("-$key")
        $start.ArgumentList.Add([string] $PSBoundParameters[$key])
    }
}
$meter = [Diagnostics.Process]::Start($start)
$sent = $false
try {
    while ($null -ne ($line = $meter.StandardOutput.ReadLine())) {
        $line
        if (!$sent -and $line.StartsWith('READY ')) {
            Push-Location $PSScriptRoot
            try {
                $order = (1..$routes.Count) -join ','
                wsl.exe -d $Distribution --exec env "PULSE_COOKIE=$HostsPath/cookie" python3 -B windows_spatial_tones.py --hosts $HostsPath --order $order --seconds 2
                $sent = $LASTEXITCODE -eq 0
            } finally { Pop-Location }
        }
    }
    $meter.WaitForExit()
    if (!$sent -or $meter.ExitCode -ne 0) { throw "Windows channel check failed for $Positions" }
} finally {
    $meter.Dispose()
}
