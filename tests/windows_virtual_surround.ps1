<#
.SYNOPSIS
Temporarily use the installed Steam Streaming Speakers for Windows surround QA.
.DESCRIPTION
Run in PowerShell 7. Inspection and self-test are read-only. -Channels opts
into changing the mix format of an idle, non-default Steam virtual device.
Ctrl+C, the stop file or the time limit restores the original device format
if it still belongs to this run and remains a non-default device. Wait for
RESTORED before closing the process. A forced process exit skips cleanup.
Optionally create SwitchFile to change once to the other surround layout.
No volume, mute or default playback assignment is set here.
#>
[CmdletBinding(DefaultParameterSetName='Inspect')]
param(
    [Parameter(ParameterSetName='Test', Mandatory)] [switch] $SelfTest,
    [Parameter(ParameterSetName='Inspect')] [switch] $InfoOnly,
    [Parameter(ParameterSetName='Run', Mandatory)] [ValidateSet(6,8)] [int] $Channels,
    [Parameter(ParameterSetName='Run', Mandatory)] [string] $StopFile,
    [Parameter(ParameterSetName='Run')] [string] $SwitchFile,
    [Parameter(ParameterSetName='Run')] [ValidateRange(1,1800)] [int] $Seconds = 600
)
$ErrorActionPreference = 'Stop'

function New-SurroundFormat([byte[]]$Source, [int]$Count) {
    if ($Source.Length -ne 40 -or [BitConverter]::ToUInt16($Source,0) -ne 65534 -or
        [BitConverter]::ToUInt16($Source,16) -ne 22 -or
        [BitConverter]::ToUInt32($Source,4) -ne 48000 -or
        [BitConverter]::ToUInt16($Source,14) -notin 16,24,32 -or
        [Guid]::new([byte[]]($Source[24..39])) -ne [Guid]'00000001-0000-0010-8000-00aa00389b71') {
        throw 'Expected a 48 kHz extensible PCM device format'
    }
    $mask = switch ($Count) { 6 { 0x3F } 8 { 0x63F } default { throw 'Expected 6 or 8 channels' } }
    $align = $Count * [BitConverter]::ToUInt16($Source,14) / 8
    $target = $Source.Clone()
    [BitConverter]::GetBytes([uint16]$Count).CopyTo($target,2)
    [BitConverter]::GetBytes([uint32](48000*$align)).CopyTo($target,8)
    [BitConverter]::GetBytes([uint16]$align).CopyTo($target,12)
    [BitConverter]::GetBytes([uint32]$mask).CopyTo($target,20)
    return ,$target
}

function Set-LeasedFormat($Lease, [string]$Next, [switch]$Initial, [switch]$Restore) {
    if ($Lease.Lost) { throw 'Device format ownership was lost' }
    $previous = $Lease.Current
    $verifying = $false
    for ($i=0; $i -lt 40; ++$i) {
        if ($i) { Start-Sleep -Milliseconds 125 }
        try {
            # Recheck all three default roles and the exact source format
            # before every write, including retries. Only startup needs idle.
            if (!$verifying) { & $Lease.Check $Initial.IsPresent }
            $actual = & $Lease.Read
        } catch [Runtime.InteropServices.COMException] {
            if ($i -eq 39) { throw }
            continue
        }
        if (($verifying -or $Restore) -and $actual -ceq $Next) {
            $Lease.Current = $Next
            return
        }
        if ($actual -cne $previous) {
            $Lease.Lost = $true
            throw "Steam format changed outside this run. Leaving $actual untouched."
        }
        if ($verifying) { continue }
        if ($actual -ceq $Next) { return }
        try {
            & $Lease.Write $Next
        } catch [Runtime.InteropServices.COMException] {
            if (!$Restore -or $i -eq 39) { throw }
            continue
        }
        $Lease.Current = $Next
        $verifying = $true
    }
    throw "Failed to verify Steam Streaming Speakers format $Next"
}

if ($SelfTest) {
    $source = [Convert]::FromHexString('FEFF020080BB000000DC05000800200016002000030000000100000000001000800000AA00389B71')
    $before = [Convert]::ToHexString($source)
    foreach ($count in 6,8) {
        $format = New-SurroundFormat $source $count
        $expectedMask = if ($count -eq 6) { 0x3F } else { 0x63F }
        if ([BitConverter]::ToUInt16($format,2) -ne $count -or
            [BitConverter]::ToUInt32($format,8) -ne 48000*4*$count -or
            [BitConverter]::ToUInt16($format,12) -ne 4*$count -or
            [BitConverter]::ToUInt32($format,20) -ne $expectedMask -or
            [Convert]::ToHexString($source) -ne $before) {throw 'Bad layout or changed original'}
    }
    foreach ($bad in 0,2,4,10) {
        $rejected = $false
        try { $null = New-SurroundFormat $source $bad } catch { $rejected = $true }
        if (!$rejected) {throw "Accepted $bad channels"}
    }
    $source[0] = 1
    $rejected = $false
    try { $null = New-SurroundFormat $source 6 } catch { $rejected = $true }
    if (!$rejected) {throw 'Accepted a non-extensible format'}
    'PASS  5.1 and 7.1 formats, snapshot preservation and invalid layouts'

    # No registry or endpoint access. The fake driver records every attempted
    # write, including the ones that fail during an asynchronous device reset.
    $fake = @{ Format='original'; Writes=0; ReadFailures=0; WriteFailures=0; Default=$false }
    $lease = @{
        Current='original'
        Check={ param($idle)
            if ($fake.Default) { throw 'Became default' }
            $fake.CheckedIdle = $idle
        }
        Read={
            if ($fake.ReadFailures -gt 0) {
                $fake.ReadFailures--
                throw [Runtime.InteropServices.COMException]::new('Temporary read failure')
            }
            $fake.Format
        }
        Write={ param($value)
            $fake.Writes++
            if ($fake.WriteFailures -gt 0) {
                $fake.WriteFailures--
                if ($fake.External) { $fake.Format = $fake.External }
                throw [Runtime.InteropServices.COMException]::new('Temporary write failure')
            }
            $fake.Format = $value
        }
    }
    function Assert-Refused([string]$Next, [switch]$Restore) {
        $writes = $fake.Writes
        $rejected = $false
        try { Set-LeasedFormat $lease $Next -Restore:$Restore } catch { $rejected = $true }
        if (!$rejected -or $fake.Writes -ne $writes) { throw "Unsafe write of $Next" }
    }
    Set-LeasedFormat $lease 'six' -Initial
    if (!$fake.CheckedIdle) { throw 'Skipped initial idle check' }
    $fake.Default = $true
    Assert-Refused 'eight'
    Assert-Refused 'original' -Restore
    $fake.Default = $false
    Set-LeasedFormat $lease 'eight'
    if ($fake.CheckedIdle) { throw 'A live switch must allow the test streams' }
    $fake.ReadFailures = $fake.WriteFailures = 1
    Set-LeasedFormat $lease 'original' -Restore
    if ($fake.Format -ne 'original' -or $fake.Writes -ne 4) { throw 'Failed to retry restoration' }
    Set-LeasedFormat $lease 'six' -Initial
    $fake.Format = 'eight'
    Assert-Refused 'original' -Restore
    if (!$lease.Lost) { throw 'Claimed an unused alternate layout' }
    $fake.Format = 'six'
    Assert-Refused 'original' -Restore
    $lease.Lost = $false
    $fake.Format = 'original'
    Assert-Refused $lease.Current
    if (!$lease.Lost) { throw 'Ignored an external change while waiting' }
    $fake.Format = 'six'
    $lease.Lost = $false
    $fake.WriteFailures = 1
    $fake.External = 'external'
    $writes = $fake.Writes
    try { Set-LeasedFormat $lease 'original' -Restore } catch {}
    if (!$lease.Lost -or $fake.Writes -ne $writes + 1 -or $fake.Format -ne 'external') {
        throw 'Overwrote an external change during restore retry'
    }
    'PASS  idle checks, default role changes, transient errors and external format changes'
    return
}

if (!$IsWindows) { throw 'Use PowerShell 7 on Windows' }

# Only allow the installed Steam virtual render driver, never a partial
# friendly-name match or a user-supplied device. Registry access is read-only.
$render = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
$steam = @(Get-ChildItem -LiteralPath $render | Where-Object {
    ($_.GetValue('DeviceState') -band 1) -and
    (Get-ItemProperty -LiteralPath "$($_.PSPath)\Properties").'{b3f8fa53-0004-438e-9003-51a46e139bfc},6' -ceq 'Steam Streaming Speakers'
})
if ($steam.Count -ne 1) {throw 'Expected one active Steam Streaming Speakers endpoint'}
$id = '{0.0.0.00000000}.' + $steam[0].PSChildName

if (!('Marslight.QA.SteamRender' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace Marslight.QA {
    // The device format interface used by Sunshine for Steam Streaming Speakers.
    // https://github.com/LizardByte/Sunshine/blob/master/src/platform/windows/PolicyConfig.h
    [ComImport, Guid("870AF99C-171D-4F9E-AF0D-E63DF40C2BC9")] class Policy {}
    [ComImport, Guid("F8679F50-850A-41CF-9C72-430F290290C8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IFormats {
        void Skip();
        void GetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string id, int original, out IntPtr format);
        void SkipReset();
        void SetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string id,
            [In, MarshalAs(UnmanagedType.LPArray, SizeConst=40)] byte[] format,
            [In, Out, MarshalAs(UnmanagedType.LPArray, SizeConst=40)] byte[] mix);
    }
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class Enumerator {}
    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDevices {
        void Skip();
        void GetDefaultAudioEndpoint(int flow, int role, out IDevice endpoint);
        void GetDevice([MarshalAs(UnmanagedType.LPWStr)] string id, out IDevice endpoint);
    }
    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDevice {
        void Activate(ref Guid iid, uint clsctx, IntPtr param, [MarshalAs(UnmanagedType.IUnknown)] out object value);
        void Skip();
        void GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
    }
    [ComImport, Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IManager {
        void Skip(); void Skip2();
        void GetSessionEnumerator(out ISessions sessions);
    }
    [ComImport, Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface ISessions {
        void GetCount(out int n);
        void GetSession(int index, out IControl session);
    }
    [ComImport, Guid("F4B1A599-7266-4319-A8CA-E70ACB11E8CD"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IControl { void GetState(out int state); }

    public static class SteamRender {
        public static void Check(string id, bool requireIdle) {
            var devices = (IDevices)new Enumerator();
            IDevice device = null;
            object manager = null;
            ISessions sessions = null;
            try {
                for (int role = 0; role < 3; ++role) {
                    devices.GetDefaultAudioEndpoint(0, role, out var current);
                    try {
                        current.GetId(out string other);
                        if (String.Equals(id, other, StringComparison.OrdinalIgnoreCase))
                            throw new InvalidOperationException("The virtual device is a system default.");
                    } finally { Marshal.ReleaseComObject(current); }
                }
                if (!requireIdle) return;
                devices.GetDevice(id, out device);
                Guid iid = typeof(IManager).GUID;
                device.Activate(ref iid, 23, IntPtr.Zero, out manager);
                ((IManager)manager).GetSessionEnumerator(out sessions);
                sessions.GetCount(out int n);
                for (int i = 0; i < n; ++i) {
                    sessions.GetSession(i, out var session);
                    try {
                        session.GetState(out int state);
                        if (state == 1) throw new InvalidOperationException("The virtual device is in use.");
                    } finally { Marshal.ReleaseComObject(session); }
                }
            } finally {
                if (sessions != null) Marshal.ReleaseComObject(sessions);
                if (manager != null) Marshal.ReleaseComObject(manager);
                if (device != null) Marshal.ReleaseComObject(device);
                Marshal.ReleaseComObject(devices);
            }
        }
        public static byte[] Read(string id) {
            var policy = (IFormats)new Policy();
            IntPtr format = IntPtr.Zero;
            try {
                policy.GetDeviceFormat(id, 0, out format);
                if (format == IntPtr.Zero || Marshal.ReadInt16(format,16) != 22)
                    throw new InvalidOperationException("Expected WAVEFORMATEXTENSIBLE");
                var bytes = new byte[40];
                Marshal.Copy(format, bytes, 0, bytes.Length);
                return bytes;
            } finally {
                Marshal.FreeCoTaskMem(format);
                Marshal.ReleaseComObject(policy);
            }
        }
        public static void Apply(string id, byte[] format) {
            if (format.Length != 40) throw new ArgumentException("Expected a complete format");
            var policy = (IFormats)new Policy();
            try { policy.SetDeviceFormat(id, (byte[])format.Clone(), new byte[40]); }
            finally { Marshal.ReleaseComObject(policy); }
        }
    }
}
'@
}

$original = [Marslight.QA.SteamRender]::Read($id)
"Steam Streaming Speakers $id"
"Original format $([Convert]::ToHexString($original))"
if ($InfoOnly -or !$Channels) {
    & "$PSScriptRoot/windows_spatial_meter.ps1" -InfoOnly -EndpointId $id
    [Marslight.QA.SteamRender]::Check($id,$true)
    'Idle and separate from all default render roles'
    return
}

if ((Test-Path -LiteralPath $StopFile) -or ($SwitchFile -and (Test-Path -LiteralPath $SwitchFile))) {
    throw 'Use fresh stop and switch file paths'
}
$target = [Convert]::ToHexString((New-SurroundFormat $original $Channels))
$alternate = [Convert]::ToHexString((New-SurroundFormat $original (14 - $Channels)))
$lease = @{
    Current = [Convert]::ToHexString($original)
    Check = { param($idle) [Marslight.QA.SteamRender]::Check($id,$idle) }
    Read = { [Convert]::ToHexString([Marslight.QA.SteamRender]::Read($id)) }
    Write = { param($value) [Marslight.QA.SteamRender]::Apply($id,[Convert]::FromHexString($value)) }
}
$created = $false
$mutex = [Threading.Mutex]::new($true,'Local\Marslight.SteamSurround.QA',[ref]$created)
if (!$created) {
    $mutex.Dispose()
    throw 'Another Steam surround test is running'
}
try {
    Set-LeasedFormat $lease $target -Initial
    & "$PSScriptRoot/windows_spatial_meter.ps1" -InfoOnly -EndpointId $id -ExpectedChannels $Channels
    "READY  Create $StopFile to restore, or wait $Seconds seconds."
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while ($timer.Elapsed.TotalSeconds -lt $Seconds -and !(Test-Path -LiteralPath $StopFile)) {
        if ($SwitchFile -and (Test-Path -LiteralPath $SwitchFile)) {
            # Switch exactly once with the four test streams still connected.
            Set-LeasedFormat $lease $alternate
            & "$PSScriptRoot/windows_spatial_meter.ps1" -InfoOnly -EndpointId $id -ExpectedChannels (14 - $Channels)
            'SWITCHED'
            $SwitchFile = $null
        } else {
            # Relinquish ownership on the first observed external change,
            # even if a later change would put the same layout back.
            Set-LeasedFormat $lease $lease.Current
        }
        Start-Sleep -Milliseconds 500
    }
} finally {
    try {
        if (!$lease.Lost) {
            Set-LeasedFormat $lease ([Convert]::ToHexString($original)) -Restore
            'RESTORED  Verified the original device format.'
        }
    } finally {
        $mutex.ReleaseMutex()
        $mutex.Dispose()
    }
}
