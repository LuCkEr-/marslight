<#
.SYNOPSIS
Poll Windows render meters during the Sunshine test card run.
.EXAMPLE
pwsh -NoProfile -File tests/windows_audio_meter.ps1 -Seconds 20 -IntervalMs 100
.DESCRIPTION
Reads normalized peaks only. The endpoint peak is the entire output mix.
Only active Marslight, mstsc, msrdc and Python sessions are shown. Use
-ProcessId to further restrict them to known test processes. No capture device, stream,
sample data, volume control or endpoint preference is opened for writing.
#>
[CmdletBinding()]
param(
    [ValidateRange(1, 3600)] [int] $Seconds = 15,
    [ValidateRange(20, 2000)] [int] $IntervalMs = 100,
    [int[]] $ProcessId = @()
)

$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'This probe requires Windows Core Audio.'
}

if (-not ('Marslight.QA.RenderMeter' -as [type])) {
    Add-Type -ErrorAction Stop -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;

namespace Marslight.QA {
    // Only the read methods we invoke are declared. Unused COM slots are
    // placeholders, in the order specified by mmdeviceapi.h and audiopolicy.h.
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    class MMDeviceEnumerator {}

    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceEnumerator {
        void EnumAudioEndpoints(int flow, uint mask, out IMMDeviceCollection devices);
        void GetDefaultAudioEndpoint(int flow, int role, out IMMDevice device);
    }

    [ComImport, Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceCollection {
        void GetCount(out uint count);
        void Item(uint index, out IMMDevice device);
    }

    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDevice {
        void Activate(ref Guid iid, uint context, IntPtr args,
            [MarshalAs(UnmanagedType.IUnknown)] out object value);
        void OpenPropertyStore(uint mode, out IPropertyStore store);
        void GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
    }

    [StructLayout(LayoutKind.Sequential)]
    struct PropertyKey { public Guid Group; public uint Id; }
    [StructLayout(LayoutKind.Explicit, Size=24)]
    struct PropVariant {
        [FieldOffset(0)] public ushort Type;
        [FieldOffset(8)] public IntPtr Text;
    }

    [ComImport, Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IPropertyStore {
        void Unused1(); void Unused2();
        void GetValue(ref PropertyKey key, out PropVariant value);
    }

    [ComImport, Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioSessionManager2 {
        void Unused1(); void Unused2();
        void GetSessionEnumerator(out IAudioSessionEnumerator sessions);
    }

    [ComImport, Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioSessionEnumerator {
        void GetCount(out int count);
        void GetSession(int index, [MarshalAs(UnmanagedType.IUnknown)] out object session);
    }

    [ComImport, Guid("BFB7FF88-7239-4FC9-8FA2-07C950BE9C6D"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioSessionControl2 {
        void GetState(out int state);
        void GetDisplayName([MarshalAs(UnmanagedType.LPWStr)] out string name);
        void Unused3(); void Unused4(); void Unused5(); void Unused6();
        void Unused7(); void Unused8(); void Unused9(); void Unused10(); void Unused11();
        [PreserveSig] int GetProcessId(out int pid);
    }

    [ComImport, Guid("C02216F6-8C67-4B5B-9D00-D008E73E0064"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioMeterInformation {
        void GetPeakValue(out float peak);
    }

    public sealed class Reading {
        public string Label;
        public float Peak;
    }

    public static class RenderMeter {
        const int Render = 0, Multimedia = 1, ActiveSession = 1;
        const uint ActiveDevice = 1, ReadOnly = 0, AllContexts = 23;
        static readonly Regex Allowed = new Regex(
            @"^(?:marslight|mstsc|msrdc|pythonw?(?:[0-9]+(?:\.[0-9]+)*)?)$",
            RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);

        [DllImport("ole32.dll")]
        static extern int PropVariantClear(ref PropVariant value);

        static void Release(object value) {
            if (value != null) Marshal.ReleaseComObject(value);
        }

        static string Label(string text) {
            return Regex.Replace(text ?? "", @"[\p{C}""]", " ").Trim();
        }

        static string DeviceName(IMMDevice device) {
            var property = new PropertyKey {
                Group = new Guid("A45C254E-DF1C-4EFD-8020-67D146A850E0"), Id = 14
            };
            IPropertyStore store = null;
            PropVariant value = new PropVariant();
            try {
                device.OpenPropertyStore(ReadOnly, out store);
                store.GetValue(ref property, out value);
                if (value.Type == 31) return Label(Marshal.PtrToStringUni(value.Text));
            } catch (COMException) {
                // Some virtual drivers have no friendly-name property.
            } finally {
                PropVariantClear(ref value);
                Release(store);
            }
            return "Render device";
        }

        static string Target(int pid, int[] filter) {
            if (pid <= 0 || (filter.Length > 0 && Array.IndexOf(filter, pid) < 0)) return null;
            try {
                using (Process process = Process.GetProcessById(pid)) {
                    string name = process.ProcessName;
                    if (Allowed.IsMatch(name)) return name;
                }
            } catch (ArgumentException) {
            } catch (InvalidOperationException) {
            } catch (System.ComponentModel.Win32Exception) {
                // A process may disappear between the two queries.
            }
            return null;
        }

        static void Sessions(IMMDevice device, string endpoint, int[] filter, List<Reading> results) {
            object manager = null;
            IAudioSessionEnumerator sessions = null;
            try {
                Guid iid = typeof(IAudioSessionManager2).GUID;
                device.Activate(ref iid, AllContexts, IntPtr.Zero, out manager);
                ((IAudioSessionManager2)manager).GetSessionEnumerator(out sessions);
                int count;
                sessions.GetCount(out count);
                for (int i = 0; i < count; ++i) {
                    object session = null;
                    try {
                        sessions.GetSession(i, out session);
                        var control = (IAudioSessionControl2)session;
                        int state, pid;
                        control.GetState(out state);
                        if (state != ActiveSession || control.GetProcessId(out pid) != 0) continue;
                        string process = Target(pid, filter);
                        if (process == null) continue;
                        // Never query a display name for an unrelated process.
                        string display;
                        control.GetDisplayName(out display);
                        display = Label(display);
                        if (display.Length == 0) display = "(unnamed)";
                        float peak;
                        ((IAudioMeterInformation)session).GetPeakValue(out peak);
                        results.Add(new Reading {
                            Label = String.Format("process={0}.exe pid={1} session=\"{2}\" {3}",
                                process, pid, display, endpoint),
                            Peak = peak
                        });
                    } catch (COMException) {
                        // Closed between enumeration and measurement.
                    } finally {
                        Release(session);
                    }
                }
            } finally {
                Release(sessions);
                Release(manager);
            }
        }

        public static Reading[] Poll(int[] filter) {
            var results = new List<Reading>();
            var enumerator = (IMMDeviceEnumerator)new MMDeviceEnumerator();
            IMMDevice primary = null;
            IMMDeviceCollection devices = null;
            try {
                string defaultId = null;
                try {
                    enumerator.GetDefaultAudioEndpoint(Render, Multimedia, out primary);
                    primary.GetId(out defaultId);
                } catch (COMException error) {
                    // E_NOTFOUND is possible during a default route transition.
                    if (error.HResult != unchecked((int)0x80070490)) throw;
                }
                enumerator.EnumAudioEndpoints(Render, ActiveDevice, out devices);
                uint count;
                devices.GetCount(out count);
                for (uint i = 0; i < count; ++i) {
                    IMMDevice device = null;
                    object meter = null;
                    try {
                        devices.Item(i, out device);
                        string id;
                        device.GetId(out id);
                        string endpoint = "endpoint=\"" + DeviceName(device) + "\"";
                        int before = results.Count;
                        try {
                            Sessions(device, endpoint, filter, results);
                        } catch (COMException) {
                            // A driver without session support can still have
                            // a readable default endpoint meter.
                        }
                        // Include the default speaker mix and any other sink
                        // carrying a selected test client or test card.
                        if (id != defaultId && results.Count == before) continue;
                        Guid iid = typeof(IAudioMeterInformation).GUID;
                        device.Activate(ref iid, AllContexts, IntPtr.Zero, out meter);
                        float peak;
                        ((IAudioMeterInformation)meter).GetPeakValue(out peak);
                        results.Add(new Reading {
                            Label = (id == defaultId ? "default " : "output ") + endpoint,
                            Peak = peak
                        });
                    } catch (COMException) {
                        // Devices can disappear when Sunshine changes routing.
                    } finally {
                        Release(meter);
                        Release(device);
                    }
                }
            } finally {
                Release(devices);
                Release(primary);
                Release(enumerator);
            }
            return results.ToArray();
        }
    }
}
'@
}

$culture = [Globalization.CultureInfo]::InvariantCulture
$maxima = @{}
$timer = [Diagnostics.Stopwatch]::StartNew()
$until = 1000 * $Seconds
$next = 0L
do {
    $stamp = [DateTime]::UtcNow.ToString('HH:mm:ss.fffZ', $culture)
    foreach ($row in [Marslight.QA.RenderMeter]::Poll($ProcessId)) {
        $key = $row.Label
        $maxima[$key] = [Math]::Max([double]$maxima[$key], [double]$row.Peak)
        "$stamp $key peak=$($row.Peak.ToString('0.000000', $culture))"
    }
    $next += $IntervalMs
    $delay = [Math]::Min([long]$until, $next) - $timer.ElapsedMilliseconds
    if ($delay -gt 0) {
        Start-Sleep -Milliseconds $delay
    } else {
        $next = $timer.ElapsedMilliseconds
    }
} while ($timer.ElapsedMilliseconds -lt $until)

if ($maxima.Count -eq 0) {
    throw 'No render endpoint could be metered.'
}
foreach ($key in $maxima.Keys | Sort-Object) {
    "max $key peak=$($maxima[$key].ToString('0.000000', $culture))"
}
if (-not ($maxima.Keys -like 'process=*')) {
    'No matching active audio session was observed.'
}
