# Starts the editor in the interactive session of the test VM at one display scaling and takes a
# screenshot of the screen: the explorer, an open file, the bottom panel with the terminal.
#   look-shot.ps1 -Scale 125 -Out C:\taco\look\shot-125.png
# Reads C:\taco\look\config\machine.toml (the theme) through TACO_CONFIG_DIR, opens the project in
# C:\taco\look\project. The window is moved to cover the whole screen, which is 1280 x 800 device
# pixels less the taskbar), so the picture shows what a person with that scaling sees. Writes <Out>.done at the end.
param(
    [int]$Scale = 100,
    [string]$Out = 'C:\taco\look\shot.png',
    [string]$Exe = 'C:\taco\look\taco-look.exe',
    [int]$Width = 1280,
    [int]$Height = 800,
    [switch]$Keys
)
$ErrorActionPreference = 'Continue'
Remove-Item "$Out.done", $Out -ErrorAction SilentlyContinue
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class Win {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool repaint);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
}
'@
[void][Win]::SetProcessDPIAware()
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

& "$PSScriptRoot\set-dpi.ps1" $Scale | Out-String | Write-Host
Start-Sleep -Seconds 3

$env:TACO_CONFIG_DIR = 'C:\taco\look\config'
$p = Start-Process -FilePath $Exe -ArgumentList 'C:\taco\look\project' -PassThru
for ($i = 0; $i -lt 60 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 500; $p.Refresh() }
$h = $p.MainWindowHandle
[void][Win]::ShowWindow($h, 9)
$area = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea
[void][Win]::MoveWindow($h, $area.X, $area.Y, $area.Width, $area.Height, $true)
[void][Win]::SetForegroundWindow($h)
Start-Sleep -Seconds 4
if ($Keys) {
    [System.Windows.Forms.SendKeys]::SendWait('^p'); Start-Sleep -Milliseconds 800
    [System.Windows.Forms.SendKeys]::SendWait('main.rs'); Start-Sleep -Milliseconds 800
    [System.Windows.Forms.SendKeys]::SendWait('{ENTER}'); Start-Sleep -Milliseconds 1500
    [System.Windows.Forms.SendKeys]::SendWait('^j'); Start-Sleep -Seconds 3
}
$bmp = New-Object System.Drawing.Bitmap $Width, $Height
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen(0, 0, 0, 0, $bmp.Size)
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
'done' | Set-Content "$Out.done"
