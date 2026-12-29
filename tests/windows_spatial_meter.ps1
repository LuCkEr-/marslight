<#
.SYNOPSIS
Check Marslight speaker placement on a Windows render endpoint.
.EXAMPLE
pwsh -NoProfile -File tests/windows_spatial_meter.ps1 -InfoOnly
.EXAMPLE
./tests/windows_spatial_meter.ps1 -InfoOnly -EndpointId $renderId -ExpectedChannels 6
.EXAMPLE
pwsh -NoProfile -File tests/windows_spatial_meter.ps1 -Positions 'fl,fr,rl,rr' -Muted 2
.DESCRIPTION
After READY start the markers from windows_spatial_tones.py on the hosts,
or run windows_spatial_check.ps1 to coordinate both. List destinations
in host order, including a muted host.
Use direct for normal stereo, left/right, front/rear or fl/fr/rl/rr.
EndpointId is a native MMDevice ID. Omit it to use the default console
output. ExpectedChannels checks both the channel count and speaker map,
including during InfoOnly. An explicit endpoint never falls back to default.
The meter uses the shared Windows playback mix. Other sounds can affect
the result. Only marker powers are accumulated. No audio is stored, no
microphone is opened, and no volume or device settings are changed.
SelfTest generates synthetic input internally and opens no endpoint.
#>
[CmdletBinding(DefaultParameterSetName = 'Measure')]
param(
    [Parameter(ParameterSetName = 'Inspect', Mandatory)] [switch] $InfoOnly,
    [Parameter(ParameterSetName = 'Test', Mandatory)] [switch] $SelfTest,
    [Parameter(ParameterSetName = 'Inspect')] [Parameter(ParameterSetName = 'Measure')]
    [ValidateNotNullOrEmpty()] [ValidatePattern('\S')] [string] $EndpointId,
    [Parameter(ParameterSetName = 'Inspect')] [Parameter(ParameterSetName = 'Measure')]
    [ValidateSet('2','4','6','8')] [int] $ExpectedChannels,
    [Parameter(ParameterSetName = 'Measure')] [string] $Positions = 'direct,direct,direct,direct',
    [Parameter(ParameterSetName = 'Measure')] [ValidateRange(0, 4)] [int] $Muted = 0,
    [Parameter(ParameterSetName = 'Measure')] [ValidateRange(500, 15000)] [int] $DurationMs = 5500,
    [Parameter(ParameterSetName = 'Measure')] [ValidateRange(100, 15000)] [int] $MinDurationMs = 600
)

$ErrorActionPreference = 'Stop'
if (-not ('Marslight.QA.Spatial.Probe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;

namespace Marslight.QA.Spatial {
    // Read-only COM methods in mmdeviceapi.h, audioclient.h and
    // endpointvolume.h vtable order. Unused slots have no callable arguments.
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    class Enumerator {}
    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDevices {
        void Skip();
        void GetDefaultAudioEndpoint(int flow, int role, out IDevice device);
        void GetDevice([MarshalAs(UnmanagedType.LPWStr)] string id, out IDevice device);
    }
    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDevice {
        void Activate(ref Guid iid, uint clsctx, IntPtr param, [MarshalAs(UnmanagedType.IUnknown)] out object value);
        void Skip();
        void GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
        void GetState(out uint state);
    }
    [ComImport, Guid("1BE09788-6894-4089-8586-9A2A6C265AC5"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IEndpoint {
        void GetDataFlow(out int flow);
    }
    [ComImport, Guid("5CDF2C82-841E-4546-9722-0CF74078229A"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IVolume {
        void Skip1(); void Skip2(); void Skip3(); void Skip4(); void Skip5(); void Skip6();
        void GetMasterVolumeLevelScalar(out float value);
        void Skip8(); void Skip9(); void Skip10(); void Skip11(); void Skip12();
        void GetMute(out int value);
    }
    [ComImport, Guid("1CB9AD4C-DBFA-4C32-B178-C2F568A703B2"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IClient {
        void Initialize(int share, uint flags, long duration, long period, IntPtr format, IntPtr session);
        void Skip2(); void Skip3(); void Skip4(); void Skip5();
        void GetMixFormat(out IntPtr format);
        void Skip7();
        void Start();
        void Stop();
        void Skip10(); void Skip11();
        void GetService(ref Guid iid, [MarshalAs(UnmanagedType.IUnknown)] out object service);
    }
    [ComImport, Guid("C8ADBD64-E71E-48A0-A4DE-185C395CD317"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface ILoopback {
        void GetBuffer(out IntPtr data, out int frames, out uint flags, out ulong position, IntPtr timestamp);
        void ReleaseBuffer(int frames);
        void GetNextPacketSize(out int frames);
    }

    public static class Probe {
        static readonly int[] Hz = { 600, 1400, 2200, 3800 };

        // Generate the physical channels independently of the expected routing.
        // Each entry is a bitset of hosts whose markers are on one speaker.
        static void Synthetic(string name, uint mask, string positions, int muted,
                              int[] signals, bool pass, int rate = 48000, string fault = "") {
            var meter = new Meter(rate, signals.Length, mask, positions, muted);
            for (int i = 0; i < rate; ++i) {
                if (fault == "gap" && i == rate / 2) meter.Gap();
                for (int ch = 0; ch < signals.Length; ++ch) {
                    int bits = signals[ch];
                    if (fault == "sequential") bits &= i < rate / 2 ? 1 : 2;
                    if (fault == "tail" && ch == 1 && i >= rate * 9 / 10) bits |= 1;
                    double value = 0;
                    for (int h = 0; h < Hz.Length; ++h)
                        if ((bits & (1 << h)) != 0)
                            value += 1400 * Math.Sin(2 * Math.PI * Hz[h] * i / rate);
                    meter.Sample(ch, value);
                }
            }
            bool actual = meter.Verify(600, false);
            if (actual != pass) throw new Exception("Unexpected result for " + name);
            Console.WriteLine("ok  " + name);
        }

        public static void SelfTest() {
            RequireLayout(6, 0x3f, 6);
            RequireLayout(6, 0x60f, 6);
            RequireLayout(8, 0x63f, 8);
            ExpectRefusal("stereo instead of 5.1", () => RequireLayout(2, 3, 6));
            ExpectRefusal("maskless stereo instead of 7.1", () => RequireLayout(2, 0, 8));
            ExpectRefusal("5.1 instead of 7.1", () => RequireLayout(6, 0x3f, 8));
            ExpectRefusal("stereo mask on six channels", () => RequireLayout(6, 3, 6));
            ExpectRefusal("ambiguous eight channels", () => RequireLayout(8, 0, 8));
            ExpectRefusal("nonstandard 7.1 wide speakers", () => RequireLayout(8, 0xff, 8));
            ExpectRefusal("different endpoint", () => RequireEndpoint("wanted", "other", 0, 1));
            ExpectRefusal("input endpoint", () => RequireEndpoint("wanted", "wanted", 1, 1));
            ExpectRefusal("inactive endpoint", () => RequireEndpoint("wanted", "wanted", 0, 2));
            RequireEndpoint("wanted", "wanted", 0, 1);
            Synthetic("normal four-host stereo", 3, "direct,direct,direct,direct", 0, new[] {15, 15}, true);
            Synthetic("two players at 44.1 kHz", 0, "left,right", 0, new[] {1, 2}, true, 44100);
            Synthetic("corners folded to stereo", 3, "fl,fr,rl,rr", 0, new[] {5, 10}, true);
            Synthetic("quad", 0x33, "fl,fr,rl,rr", 0, new[] {1, 2, 4, 8}, true);
            Synthetic("quad side after a swap", 0x603, "rr,fr,rl,fl", 0, new[] {8, 2, 4, 1}, true);
            Synthetic("5.1 rear", 0x3f, "front,rear", 0, new[] {1, 1, 0, 0, 2, 2}, true);
            Synthetic("5.1 side", 0x60f, "front,rear", 0, new[] {1, 1, 0, 0, 2, 2}, true);
            Synthetic("5.1 rear corners", 0x3f, "fl,fr,rl,rr", 0, new[] {1, 2, 0, 0, 4, 8}, true);
            Synthetic("5.1 side corners", 0x60f, "fl,fr,rl,rr", 0, new[] {1, 2, 0, 0, 4, 8}, true);
            Synthetic("7.1 rear corners with silent sides", 0x63f, "fl,fr,rl,rr", 0, new[] {1, 2, 0, 0, 4, 8, 0, 0}, true);
            Synthetic("7.1 sides instead of rears", 0x63f, "fl,fr,rl,rr", 0, new[] {1, 2, 0, 0, 0, 0, 4, 8}, false);
            Synthetic("7.1 rear left leaking into side left", 0x63f, "fl,fr,rl,rr", 0, new[] {1, 2, 0, 0, 4, 8, 4, 0}, false);
            Synthetic("7.1 rear right leaking into side right", 0x63f, "fl,fr,rl,rr", 0, new[] {1, 2, 0, 0, 4, 8, 0, 8}, false);
            Synthetic("7.1 mute", 0x63f, "fl,fr,rl,rr", 2, new[] {1, 0, 0, 0, 4, 8, 0, 0}, true);
            Synthetic("swapped", 3, "left,right", 0, new[] {2, 1}, false);
            Synthetic("missing one side", 3, "direct,direct", 0, new[] {3, 1}, false);
            Synthetic("muted host leaking into LFE", 0x3f, "left,right", 2, new[] {1, 0, 0, 2, 0, 0}, false);
            Synthetic("leak after valid interval", 3, "left,right", 0, new[] {1, 2}, false, 48000, "tail");
            Synthetic("sequential tones", 3, "left,right", 0, new[] {1, 2}, false, 48000, "sequential");
            Synthetic("discontinuous intervals", 3, "left,right", 0, new[] {1, 2}, false, 48000, "gap");
            TestFormats();
        }

        static void ExpectRefusal(string name, Action operation) {
            try { operation(); }
            catch (ArgumentException) {
                Console.WriteLine("ok  rejected " + name);
                return;
            }
            throw new Exception("Accepted " + name);
        }

        static void RequireEndpoint(string requested, string id, int flow, uint state) {
            if (!String.IsNullOrEmpty(requested) && !String.Equals(requested, id, StringComparison.OrdinalIgnoreCase))
                throw new ArgumentException("Resolved a different endpoint: " + id);
            if (flow != 0 || state != 1)
                throw new ArgumentException("Expected an active render endpoint: " + id);
        }

        static void RequireLayout(int channels, uint mask, int expected) {
            if (expected != 0 && channels != expected)
                throw new ArgumentException(String.Format("Expected {0} channels, got {1}", expected, channels));
            if (!((channels == 2 && (mask == 0 || mask == 3)) ||
                  (channels == 4 && (mask == 0x33 || mask == 0x603)) ||
                  (channels == 6 && (mask == 0x3f || mask == 0x60f)) ||
                  (channels == 8 && mask == 0x63f)))
                throw new ArgumentException(String.Format("Unsupported {0}-channel speaker mask 0x{1:X8}", channels, mask));
        }

        static void TestFormats() {
            IntPtr memory = Marshal.AllocCoTaskMem(40);
            try {
                foreach (int bits in new[] {16, 24, 32, -32}) {
                    for (int i = 0; i < 40; ++i) Marshal.WriteByte(memory, i, 0);
                    int bytes = Math.Abs(bits) / 8;
                    Marshal.WriteInt16(memory, 0, -2);
                    Marshal.WriteInt16(memory, 2, 6);
                    Marshal.WriteInt32(memory, 4, 48000);
                    Marshal.WriteInt16(memory, 12, (short)(6 * bytes));
                    Marshal.WriteInt16(memory, 14, (short)Math.Abs(bits));
                    Marshal.WriteInt16(memory, 16, 22);
                    Marshal.WriteInt32(memory, 20, 0x60f);
                    var type = new Guid((bits < 0 ? "00000003" : "00000001") + "-0000-0010-8000-00aa00389b71");
                    Marshal.StructureToPtr(type, IntPtr.Add(memory, 24), false);
                    var format = new Mix(memory);
                    if (format.Mask != 0x60f || format.Rate != 48000 || format.Channels != 6)
                        throw new Exception("Invalid WAVEFORMATEXTENSIBLE fields");
                    Marshal.WriteInt32(memory, bytes, bits < 0 ? unchecked((int)0xbf000000) : -1 << (bits - 2));
                    if (format.Read(memory, 1) != -16384) throw new Exception("Conversion error " + bits);
                }
            } finally { Marshal.FreeCoTaskMem(memory); }
            Console.WriteLine("ok  WASAPI native sample conversions");
        }

        sealed class Mix {
            public readonly int Rate, Channels, Bits;
            public readonly uint Mask;
            public readonly bool Float;

            public Mix(IntPtr ptr) {
                int tag = (ushort)Marshal.ReadInt16(ptr);
                Channels = Marshal.ReadInt16(ptr, 2);
                Rate = Marshal.ReadInt32(ptr, 4);
                Bits = Marshal.ReadInt16(ptr, 14);
                if (tag == 0xfffe && Marshal.ReadInt16(ptr, 16) >= 22) {
                    Mask = (uint)Marshal.ReadInt32(ptr, 20);
                    Guid type = (Guid)Marshal.PtrToStructure(IntPtr.Add(ptr, 24), typeof(Guid));
                    if (type == new Guid("00000001-0000-0010-8000-00aa00389b71")) tag = 1;
                    if (type == new Guid("00000003-0000-0010-8000-00aa00389b71")) tag = 3;
                }
                Float = tag == 3;
                if (Channels < 1 || Channels > 32 || Marshal.ReadInt16(ptr, 12) != Channels * Bits / 8 ||
                    !((Float && Bits == 32) || (tag == 1 && (Bits == 16 || Bits == 24 || Bits == 32))))
                    throw new ArgumentException("Unsupported WASAPI mix format " + tag + "/" + Bits);
            }

            [StructLayout(LayoutKind.Explicit)]
            struct FloatBits {
                [FieldOffset(0)] public int Raw;
                [FieldOffset(0)] public float Value;
            }

            public double Read(IntPtr ptr, int sample) {
                if (Bits == 16) return Marshal.ReadInt16(ptr, sample * 2);
                if (Bits == 24) {
                    int offset = sample * 3;
                    return Marshal.ReadInt16(ptr, offset + 1) + Marshal.ReadByte(ptr, offset) / 256.0;
                }
                int raw = Marshal.ReadInt32(ptr, sample * 4);
                if (!Float) return raw / 65536.0;
                double value = new FloatBits { Raw = raw }.Value;
                if (Double.IsNaN(value) || Double.IsInfinity(value))
                    throw new InvalidOperationException("Non-finite audio sample");
                return value * 32768.0;
            }
        }

        static void Release(object value) {
            if (value != null) Marshal.ReleaseComObject(value);
        }

        public static void Run(bool infoOnly, string positions, int muted, int durationMs, int minimumMs,
                               string endpointId, int expectedChannels) {
            const int Render = 0, ConsoleRole = 0, Shared = 0;
            const uint Loopback = 0x20000, NoPersist = 0x80000;
            var devices = (IDevices)new Enumerator();
            IDevice device = null;
            object volume = null, client = null, service = null;
            IntPtr format = IntPtr.Zero;
            try {
                // CPAL 0.18 uses eRender/eConsole for its default output.
                bool useDefault = String.IsNullOrEmpty(endpointId);
                if (useDefault) devices.GetDefaultAudioEndpoint(Render, ConsoleRole, out device);
                else devices.GetDevice(endpointId, out device);
                string id;
                device.GetId(out id);
                int flow;
                uint state;
                ((IEndpoint)device).GetDataFlow(out flow);
                device.GetState(out state);
                RequireEndpoint(endpointId, id, flow, state);
                Guid iid = typeof(IVolume).GUID;
                device.Activate(ref iid, 23, IntPtr.Zero, out volume);
                int endpointMute;
                float level;
                ((IVolume)volume).GetMute(out endpointMute);
                ((IVolume)volume).GetMasterVolumeLevelScalar(out level);
                iid = typeof(IClient).GUID;
                device.Activate(ref iid, 23, IntPtr.Zero, out client);
                var audio = (IClient)client;
                audio.GetMixFormat(out format);
                var mix = new Mix(format);
                Console.WriteLine("{0} render endpoint={1} muted={2} volume={3:P1}",
                                  useDefault ? "Default" : "Selected", id, endpointMute != 0, level);
                Console.WriteLine("rate={0} format={1}{2} channels={3} mask=0x{4:X8} speakers={5}",
                                  mix.Rate, mix.Float ? "f" : "s", mix.Bits, mix.Channels, mix.Mask,
                                  String.Join(",", Speakers(mix.Channels, mix.Mask)));
                if (expectedChannels != 0) RequireLayout(mix.Channels, mix.Mask, expectedChannels);
                if (infoOnly) return;
                var meter = new Meter(mix.Rate, mix.Channels, mix.Mask, positions, muted);
                audio.Initialize(Shared, Loopback | NoPersist, 1000000, 0, format, IntPtr.Zero);
                iid = typeof(ILoopback).GUID;
                audio.GetService(ref iid, out service);
                var stream = (ILoopback)service;
                audio.Start();
                try {
                    Console.WriteLine("READY duration_ms={0} hosts={1} muted_host={2}", durationMs, positions, muted);
                    Console.Out.Flush();
                    Measure(stream, mix, meter, durationMs);
                } finally { audio.Stop(); }
                if (!meter.Verify(minimumMs, true))
                    throw new InvalidOperationException("Speaker leakage or insufficient simultaneous marker duration");
                Console.WriteLine("PASS");
            } finally {
                Release(service);
                if (format != IntPtr.Zero) Marshal.FreeCoTaskMem(format);
                Release(client);
                Release(volume);
                Release(device);
                Release(devices);
            }
        }

        static void Measure(ILoopback stream, Mix mix, Meter meter, int durationMs) {
            const uint Discontinuity = 1, Silent = 2;
            int packets = 0, frames = 0, silent = 0, gaps = 0;
            ulong next = 0;
            var clock = Stopwatch.StartNew();
            while (clock.ElapsedMilliseconds < durationMs) {
                int count;
                stream.GetNextPacketSize(out count);
                if (count == 0) { Thread.Sleep(3); continue; }
                IntPtr ptr;
                uint flags;
                ulong position;
                stream.GetBuffer(out ptr, out count, out flags, out position, IntPtr.Zero);
                if (count == 0) continue;
                try {
                    if (packets > 0 && ((flags & Discontinuity) != 0 || (position != 0 && position != next))) {
                        meter.Gap();
                        ++gaps;
                    }
                    next = position + (uint)count;
                    ++packets;
                    frames += count;
                    bool silence = (flags & Silent) != 0;
                    if (silence) silent += count;
                    // Process each sample directly in WASAPI's own buffer.
                    for (int i = 0; i < count * mix.Channels; ++i)
                        meter.Sample(i % mix.Channels, silence ? 0 : mix.Read(ptr, i));
                } finally { stream.ReleaseBuffer(count); }
            }
            Console.WriteLine("packets={0} frames={1} silent_frames={2} discontinuities={3} elapsed_ms={4}",
                              packets, frames, silent, gaps, clock.ElapsedMilliseconds);
        }

        static string[] Speakers(int count, uint mask) {
            string[] names = { "FL","FR","FC","LFE","RL","RR","FLC","FRC","RC","SL","SR",
                               "TC","TFL","TFC","TFR","TRL","TRC","TRR" };
            if (mask == 0 && count == 2) mask = 3;
            string[] result = new string[count];
            int index = 0;
            for (int bit = 0; bit < 32; ++bit) {
                if ((mask & (1u << bit)) == 0) continue;
                if (index < count) result[index] = bit < names.Length ? names[bit] : "B" + bit;
                ++index;
            }
            if (index != count)
                for (int i = 0; i < count; ++i) result[i] = "Ch" + (i + 1);
            return result;
        }

        static int[] Routes(int channels, uint mask, string[] positions, int muted) {
            if (positions.Length < 1 || positions.Length > 4 || muted > positions.Length ||
                (positions.Length == 1 && muted != 0))
                throw new ArgumentException("Expected 1-4 hosts including at least one active host");
            RequireLayout(channels, mask, 0);
            int rear = channels == 2 ? 0 : channels == 4 ? 2 : 4;
            int[] routes = new int[positions.Length];
            for (int h = 0; h < routes.Length; ++h) {
                switch (positions[h]) {
                    case "left": case "fl": routes[h] = 1; break;
                    case "right": case "fr": routes[h] = 2; break;
                    case "direct": case "front": routes[h] = 3; break;
                    case "rl": routes[h] = 1 << rear; break;
                    case "rr": routes[h] = 2 << rear; break;
                    case "rear": routes[h] = 3 << rear; break;
                    default: throw new ArgumentException("Unknown position " + positions[h]);
                }
                if (muted == h + 1) routes[h] = 0;
            }
            return routes;
        }

        // Streaming Goertzel filters. Keep only the two recurrence values
        // per frequency and the energies of the last ten 20 ms slices.
        sealed class Meter {
            const int Width = 10;
            const double MinRms = 60, MaxLeakRms = 30;
            readonly int channels, length;
            readonly string[] positions, labels;
            readonly int[] routes;
            readonly double[] coeff = new double[4];
            readonly double[] a, b, energy, recent, peak, single;
            int frames, slices, run, longest, matched, slot;

            public Meter(int rate, int count, uint mask, string list, int muted) {
                if (rate < 8000 || rate > 384000 || rate % 50 != 0)
                    throw new ArgumentException("Unsupported marker sample rate " + rate);
                channels = count;
                length = rate / 50;
                labels = Speakers(count, mask);
                positions = Array.ConvertAll(list.Split(','), p => p.Trim().ToLowerInvariant());
                routes = Routes(count, mask, positions, muted);
                for (int h = 0; h < 4; ++h) coeff[h] = 2 * Math.Cos(2 * Math.PI * Hz[h] / rate);
                a = new double[4 * count];
                b = new double[a.Length];
                energy = new double[count];
                recent = new double[a.Length * Width];
                peak = new double[a.Length];
                single = new double[a.Length];
            }

            // Samples use signed 16-bit equivalent units regardless of mix format.
            public void Sample(int channel, double value) {
                energy[channel] += value * value;
                for (int h = 0; h < 4; ++h) {
                    int i = channel * 4 + h;
                    double next = value + coeff[h] * a[i] - b[i];
                    b[i] = a[i];
                    a[i] = next;
                }
                if (channel == channels - 1 && ++frames == length) FinishSlice();
            }

            void FinishSlice() {
                bool complete = frames == length;
                bool simultaneous = complete;
                for (int ch = 0; ch < channels; ++ch) {
                    double total = energy[ch] / length, wanted = 0;
                    bool required = false;
                    for (int h = 0; h < 4; ++h) {
                        int i = ch * 4 + h;
                        double power = 2 * (a[i]*a[i] + b[i]*b[i] - coeff[h]*a[i]*b[i]) / (length * length);
                        a[i] = b[i] = 0;
                        single[i] = Math.Max(single[i], power);
                        recent[i * Width + slot] = power;
                        double sum = 0;
                        for (int j = 0; j < Width; ++j) sum += recent[i * Width + j];
                        peak[i] = Math.Max(peak[i], sum / Width);
                        if (h < routes.Length && (routes[h] & (1 << ch)) != 0) {
                            required = true;
                            wanted += power;
                            simultaneous &= power >= Math.Max(MinRms * MinRms, 0.04 * total);
                        }
                    }
                    if (required && wanted < 0.55 * total) simultaneous = false;
                    energy[ch] = 0;
                }
                slot = (slot + 1) % Width;
                if (complete) ++slices;
                if (simultaneous) {
                    ++matched;
                    longest = Math.Max(longest, ++run);
                } else run = 0;
                frames = 0;
            }

            public void Gap() {
                // Include a trailing leak, never count a partial window as a match.
                if (frames != 0) FinishSlice();
                run = 0;
                Array.Clear(recent, 0, recent.Length);
            }

            public bool Verify(int minimumMs, bool print) {
                Gap();
                bool ok = longest * 20 >= minimumMs;
                if (print) {
                    Console.WriteLine("20ms slices={0} simultaneous={1} longest_ms={2} required_ms={3}",
                                      slices, matched, longest * 20, minimumMs);
                    Console.WriteLine("Peak 200ms RMS in s16 units (minimum {0}, leakage limit {1})", MinRms, MaxLeakRms);
                }
                for (int h = 0; h < 4; ++h) {
                    string state = h >= routes.Length ? "unused" : routes[h] == 0 ? "muted" : positions[h];
                    if (print) Console.Write("Mars {0} {1,4} Hz {2,-7}", h+1, Hz[h], state);
                    for (int ch = 0; ch < channels; ++ch) {
                        int i = ch * 4 + h;
                        bool forbidden = h < routes.Length && (routes[h] & (1 << ch)) == 0;
                        // Also catch short, strong leaks hidden by the moving average.
                        bool leak = forbidden && (Math.Sqrt(peak[i]) > MaxLeakRms || Math.Sqrt(single[i]) > 120);
                        if (leak) ok = false;
                        if (print) Console.Write(" {0}={1:F1}{2}", labels[ch], Math.Sqrt(peak[i]),
                                                 leak ? "!leak(" + Math.Sqrt(single[i]).ToString("F1") + ")" : "");
                    }
                    if (print) Console.WriteLine();
                }
                return ok;
            }
        }
    }
}
'@
}
if ($SelfTest) {
    [Marslight.QA.Spatial.Probe]::SelfTest()
    return
}
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'Windows Core Audio is required for the render probe.'
}
if ($MinDurationMs -gt $DurationMs) {
    throw 'MinDurationMs must fit in the requested measurement.'
}
[Marslight.QA.Spatial.Probe]::Run($InfoOnly.IsPresent, $Positions, $Muted, $DurationMs,
                                 $MinDurationMs, $EndpointId, $ExpectedChannels)
