# Sets the display scaling of the primary display of the test VM, live, without signing out:
#   set-dpi.ps1 100|125|150|175|200
# It uses DisplayConfigSetDeviceInfo with the packet type that the Settings app uses for the
# "Scale" box. Programs started after the call see the new scale. Prints the scale in effect.
param([Parameter(Mandatory = $true)][int]$Percent)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class DisplayScale {
    [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint flags, out uint paths, out uint modes);
    [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint flags, ref uint paths, IntPtr pathInfo, ref uint modes, IntPtr modeInfo, IntPtr topology);
    [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo(IntPtr packet);
    [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo(IntPtr packet);
    static readonly int[] Steps = { 100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500 };
    const int PathSize = 72, ModeSize = 64;

    // Adapter id (8 bytes) and source id of the first active path.
    static void FirstSource(out long adapter, out uint id) {
        uint np, nm;
        if (GetDisplayConfigBufferSizes(2, out np, out nm) != 0) throw new Exception("GetDisplayConfigBufferSizes");
        IntPtr paths = Marshal.AllocHGlobal((int)np * PathSize), modes = Marshal.AllocHGlobal((int)nm * ModeSize);
        try {
            if (QueryDisplayConfig(2, ref np, paths, ref nm, modes, IntPtr.Zero) != 0) throw new Exception("QueryDisplayConfig");
            adapter = Marshal.ReadInt64(paths, 0);
            id = (uint)Marshal.ReadInt32(paths, 8);
        } finally { Marshal.FreeHGlobal(paths); Marshal.FreeHGlobal(modes); }
    }

    static IntPtr Packet(int type, int size, long adapter, uint id) {
        IntPtr p = Marshal.AllocHGlobal(size);
        for (int i = 0; i < size; i++) Marshal.WriteByte(p, i, 0);
        Marshal.WriteInt32(p, 0, type); Marshal.WriteInt32(p, 4, size);
        Marshal.WriteInt64(p, 8, adapter); Marshal.WriteInt32(p, 16, (int)id);
        return p;
    }

    // Returns the scale in effect after the call, in percent, and the range the display allows.
    public static string Set(int percent) {
        long adapter; uint id; FirstSource(out adapter, out id);
        IntPtr get = Packet(-3, 32, adapter, id);
        if (DisplayConfigGetDeviceInfo(get) != 0) throw new Exception("get DPI scale");
        int min = Marshal.ReadInt32(get, 20), max = Marshal.ReadInt32(get, 28);
        int recommended = -min;
        int want = Array.IndexOf(Steps, percent);
        if (want < 0) throw new Exception("unsupported scale " + percent);
        int rel = Math.Max(min, Math.Min(max, want - recommended));
        IntPtr set = Packet(-4, 24, adapter, id);
        Marshal.WriteInt32(set, 20, rel);
        if (DisplayConfigSetDeviceInfo(set) != 0) throw new Exception("set DPI scale");
        if (DisplayConfigGetDeviceInfo(get) != 0) throw new Exception("get DPI scale");
        return Steps[recommended + Marshal.ReadInt32(get, 24)] + "% (allowed " + Steps[0 + recommended + min] + "% to " + Steps[recommended + max] + "%, recommended " + Steps[recommended] + "%)";
    }
}
'@
$now = [DisplayScale]::Set($Percent)
"scale: $now" | Tee-Object -FilePath (Join-Path $PSScriptRoot 'set-dpi.txt')
