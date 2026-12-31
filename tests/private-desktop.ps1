#requires -Version 7.4

<#
.SYNOPSIS
Run a PowerShell script on a desktop of its own.
.EXAMPLE
./tests/private-desktop.ps1 ./tests/windows-setup.ps1 (Get-Item target/windows-release/*-setup.exe)
.DESCRIPTION
Windows can have several desktops, and only one of them is on the screen. The
windows of the script and of everything that it starts are on another one. So
they do not get in the way of the person at the computer and cannot take the
keyboard. This also works on a computer without a screen. Throws if the script
fails.
#>
[CmdletBinding()]
param([Parameter(Mandatory)] [string] $Script, [Parameter(ValueFromRemainingArguments)] [string[]] $Arguments)
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This script requires Windows.' }

if (!('Marslight.QA.PrivateDesktop' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

namespace Marslight.QA {
    public static class PrivateDesktop {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct Startup {
            public int Size;
            public string Reserved, Desktop, Title;
            public int X, Y, Width, Height, Columns, Rows, Fill, Flags;
            public short Show, MoreSize;
            public IntPtr More, Input, Output, Error;
        }
        [StructLayout(LayoutKind.Sequential)]
        struct Started { public IntPtr Process, Thread; public int ProcessId, ThreadId; }

        [DllImport("user32", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr CreateDesktopW(string name, IntPtr device, IntPtr mode, int flags,
            uint access, IntPtr security);
        [DllImport("user32")]
        static extern bool CloseDesktop(IntPtr desktop);
        [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool CreateProcessW(string program, StringBuilder command, IntPtr process,
            IntPtr thread, bool inherit, int flags, IntPtr environment, string folder,
            ref Startup startup, out Started started);
        [DllImport("kernel32")]
        static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
        [DllImport("kernel32")]
        static extern bool GetExitCodeProcess(IntPtr process, out int code);
        [DllImport("kernel32")]
        static extern bool CloseHandle(IntPtr handle);

        // Programs open their windows on the desktop of whoever starts them, so
        // the first one is enough. The desktop goes with the last one.
        public static int Run(string program, string command, string folder) {
            const uint GENERIC_ALL = 0x10000000, INFINITE = 0xFFFFFFFF;
            var startup = new Startup {
                Size = Marshal.SizeOf<Startup>(), Desktop = "marslight-" + Guid.NewGuid()
            };
            var desktop = CreateDesktopW(startup.Desktop, IntPtr.Zero, IntPtr.Zero, 0, GENERIC_ALL,
                IntPtr.Zero);
            if (desktop == IntPtr.Zero) throw new Win32Exception();
            try {
                if (!CreateProcessW(program, new StringBuilder(command), IntPtr.Zero, IntPtr.Zero,
                    true, 0, IntPtr.Zero, folder, ref startup, out var started))
                    throw new Win32Exception();
                WaitForSingleObject(started.Process, INFINITE);
                GetExitCodeProcess(started.Process, out var code);
                CloseHandle(started.Process);
                CloseHandle(started.Thread);
                return code;
            }
            finally { CloseDesktop(desktop); }
        }
    }
}
'@
}

$Script = (Resolve-Path $Script).ProviderPath
$pwsh = (Get-Process -Id $PID).Path
$command = foreach ($part in @($pwsh, '-NoProfile', '-File', $Script) + $Arguments -ne $null) {
    # A backslash in front of the quotation mark would take away its meaning.
    "`"$($part -replace '(\\+)$', '$1$1')`""
}
# cd changes the folder of PowerShell, but not the one of its process.
$code = [Marslight.QA.PrivateDesktop]::Run($pwsh, $command -join ' ', $PWD.ProviderPath)
if ($code) { throw "$(Split-Path $Script -Leaf) failed ($code)" }
