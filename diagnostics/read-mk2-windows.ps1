# Read-only probe for an explicitly selected Wave XLR MK.2 vendor interface.
# Does not stop services, claim an audio interface, or submit USB OUT transfers.
param(
    [Parameter(Mandatory = $true)]
    [string] $DevicePath,
    [switch] $IncludeStatus,
    [switch] $IncludeMeters
)
$ErrorActionPreference = 'Stop'
if ($DevicePath -notmatch '^\\\\\?\\USB#VID_0FD9&PID_00B6&MI_03#') {
    throw 'Expected a Wave XLR MK.2 (0fd9:00b6) vendor interface 3 path.'
}

if (-not ('OpenWaveMk2ReadOnly' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public sealed class OpenWaveMk2ReadOnly : IDisposable {
    [StructLayout(LayoutKind.Sequential, Pack = 1)]
    private struct Setup {
        public byte RequestType, Request;
        public ushort Value, Index, Length;
    }
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFile(string path, uint access, uint share,
        IntPtr security, uint creation, uint flags, IntPtr template);
    [DllImport("winusb.dll", SetLastError = true)]
    private static extern bool WinUsb_Initialize(SafeFileHandle file, out IntPtr handle);
    [DllImport("winusb.dll", SetLastError = true)]
    private static extern bool WinUsb_ControlTransfer(IntPtr handle, Setup setup,
        [Out] byte[] bytes, uint length, out uint transferred, IntPtr overlapped);
    [DllImport("winusb.dll")]
    private static extern bool WinUsb_Free(IntPtr handle);
    [DllImport("winusb.dll", SetLastError = true)]
    private static extern bool WinUsb_SetPipePolicy(IntPtr handle, byte pipe,
        uint policy, uint length, ref uint value);

    private SafeFileHandle file;
    private IntPtr usb;
    private bool telemetrySupported;
    public OpenWaveMk2ReadOnly(string path) {
        // The probe issues only vendor IN control transfers; request no write access.
        file = CreateFile(path, 0x80000000, 3, IntPtr.Zero, 3, 0x40000000, IntPtr.Zero);
        if (file.IsInvalid) {
            int error = Marshal.GetLastWin32Error();
            file.Dispose();
            throw new Win32Exception(error, "Cannot open the selected vendor interface (Win32 " + error + ")");
        }
        if (!WinUsb_Initialize(file, out usb)) {
            int error = Marshal.GetLastWin32Error();
            file.Dispose();
            throw new Win32Exception(error, "Cannot initialize WinUSB (Win32 " + error + ")");
        }
        uint timeout = 1000;
        if (!WinUsb_SetPipePolicy(usb, 0, 3, 4, ref timeout)) {
            int error = Marshal.GetLastWin32Error();
            Dispose();
            throw new Win32Exception(error, "Cannot bound control-transfer timeout");
        }
    }
    public byte[] Read(ushort selector) {
        if (selector == 0) telemetrySupported = false;
        ushort length;
        switch (selector) {
            case 0: length = 117; break;
            case 1: length = 6; break;
            case 4: length = 38; break;
            case 5: length = 2; break;
            case 2:
            case 6:
                if (!telemetrySupported) throw new InvalidOperationException("Telemetry requires a successful identity read for MK.2 firmware 1.0.15 or newer in the 1.x family");
                length = (ushort)(selector == 2 ? 21 : 17);
                break;
            default: throw new ArgumentOutOfRangeException("selector");
        }
        if (usb == IntPtr.Zero) throw new ObjectDisposedException("OpenWaveMk2ReadOnly");
        byte[] bytes = new byte[length];
        Setup setup = new Setup { RequestType = 0xc1, Request = 1,
            Value = selector, Index = 0x0203, Length = length };
        uint transferred;
        if (!WinUsb_ControlTransfer(usb, setup, bytes, length, out transferred, IntPtr.Zero))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "USB read failed");
        if (transferred != length) throw new InvalidOperationException("Short USB block");
        if (selector == 0)
            telemetrySupported = bytes[5] == 1 && (bytes[6] > 0 || bytes[7] >= 15);
        return bytes;
    }
    public void Dispose() {
        if (usb != IntPtr.Zero) { WinUsb_Free(usb); usb = IntPtr.Zero; }
        if (file != null) { file.Dispose(); file = null; }
    }
}
'@
}

$probe = [OpenWaveMk2ReadOnly]::new($DevicePath)
try {
    $identity = $probe.Read(0)
    $result = [ordered]@{
        firmware = '{0}.{1}.{2}' -f $identity[5], $identity[6], $identity[7]
        settings = @($probe.Read(4))
        headphones = @($probe.Read(5))
        monitor = @($probe.Read(1))
    }
    if ($IncludeStatus) {
        $status = $probe.Read(6)
        $result.status = [ordered]@{
            microphoneConnected = ($status[0] -band 1) -ne 0
            headphonesConnected = ($status[0] -band 2) -ne 0
            sampleRateHz = [BitConverter]::ToUInt32($status, 10)
            storingSettings = ($status[14] -band 1) -ne 0
            microphoneDetectionRaw = [BitConverter]::ToUInt16($status, 15)
        }
    }
    if ($IncludeMeters) {
        # Preserve the exact sample for comparison with the Linux decoder.
        # No continuous polling, USB tap changes or settings writes.
        $result.meters = [ordered]@{
            block = 2
            bytes = @($probe.Read(2))
        }
    }
    $result | ConvertTo-Json -Depth 3
} finally {
    $probe.Dispose()
}
