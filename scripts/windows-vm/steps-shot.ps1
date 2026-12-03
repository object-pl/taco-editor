# Starts the editor in the interactive session of the test VM, plays the steps of a file (keys, text,
# mouse moves, clicks, drags) and takes screenshots of the screen where the steps say so.
#   steps-shot.ps1 -Steps C:\taco\ui\steps.txt -OutDir C:\taco\ui\out [-Scale 100]
# One step a line; blank lines and lines that start with # are skipped:
#   keys <SendKeys text>      e.g. keys ^+f
#   type <text>               typed as it is (the characters + ^ % ~ ( ) { } [ ] are escaped)
#   move X,Y                  the pointer to a point of the screen, in device pixels
#   click X,Y                 left button down and up there
#   down X,Y / up X,Y         the left button alone, for a drag; the pointer goes there first
#   drag X1,Y1 X2,Y2          down, moves in 12 steps, hold; the button stays down (finish with up X,Y)
#   wait MS
#   shot NAME                 writes <OutDir>\NAME.png
# The window covers the work area of the screen. Writes <OutDir>\done at the end.
param(
    [string]$Steps = 'C:\taco\ui\steps.txt',
    [string]$OutDir = 'C:\taco\ui\out',
    [string]$Exe = 'C:\taco\ui\taco-ui.exe',
    [int]$Scale = 100,
    [int]$Width = 1280,
    [int]$Height = 800
)
$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force $OutDir | Out-Null
Start-Transcript -Path "$OutDir\log.txt" -Force | Out-Null
Remove-Item "$OutDir\done" -ErrorAction SilentlyContinue
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class Win {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool repaint);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
}
'@
[void][Win]::SetProcessDPIAware()
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

if ($Scale -ne 100) { & "$PSScriptRoot\set-dpi.ps1" $Scale | Out-String | Write-Host; Start-Sleep -Seconds 3 }

$env:TACO_CONFIG_DIR = 'C:\taco\ui\config'
$p = Start-Process -FilePath $Exe -ArgumentList 'C:\taco\ui\project' -PassThru
for ($i = 0; $i -lt 60 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 500; $p.Refresh() }
$h = $p.MainWindowHandle
[void][Win]::ShowWindow($h, 9)
$area = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea
[void][Win]::MoveWindow($h, $area.X, $area.Y, $area.Width, $area.Height, $true)
[void][Win]::SetForegroundWindow($h)
Start-Sleep -Seconds 4

function Point($s) { $a = $s.Split(','); return @([int]$a[0], [int]$a[1]) }
function Escape-Keys($s) { return [regex]::Replace($s, '[+^%~(){}\[\]]', { param($m) '{' + $m.Value + '}' }) }
function Mouse($flags) { [Win]::mouse_event($flags, 0, 0, 0, [UIntPtr]::Zero) }
$LEFTDOWN = 2; $LEFTUP = 4
$pos = @(0, 0)

foreach ($line in Get-Content $Steps) {
    $line = $line.Trim()
    if ($line -eq '' -or $line.StartsWith('#')) { continue }
    $cmd, $arg = $line -split ' ', 2
    switch ($cmd) {
        'keys' { [System.Windows.Forms.SendKeys]::SendWait($arg); Start-Sleep -Milliseconds 700 }
        'type' { [System.Windows.Forms.SendKeys]::SendWait((Escape-Keys $arg)); Start-Sleep -Milliseconds 700 }
        'move' { $pos = Point $arg; [void][Win]::SetCursorPos($pos[0], $pos[1]); Start-Sleep -Milliseconds 700 }
        'click' { $pos = Point $arg; [void][Win]::SetCursorPos($pos[0], $pos[1]); Start-Sleep -Milliseconds 150; Mouse $LEFTDOWN; Start-Sleep -Milliseconds 80; Mouse $LEFTUP; Start-Sleep -Milliseconds 700 }
        'down' { $pos = Point $arg; [void][Win]::SetCursorPos($pos[0], $pos[1]); Start-Sleep -Milliseconds 150; Mouse $LEFTDOWN; Start-Sleep -Milliseconds 300 }
        'up' { $pos = Point $arg; [void][Win]::SetCursorPos($pos[0], $pos[1]); Start-Sleep -Milliseconds 150; Mouse $LEFTUP; Start-Sleep -Milliseconds 700 }
        'drag' {
            $a, $b = $arg -split ' '
            $from = Point $a; $to = Point $b
            [void][Win]::SetCursorPos($from[0], $from[1]); Start-Sleep -Milliseconds 150
            Mouse $LEFTDOWN; Start-Sleep -Milliseconds 200
            for ($k = 1; $k -le 12; $k++) {
                [void][Win]::SetCursorPos([int]($from[0] + ($to[0] - $from[0]) * $k / 12), [int]($from[1] + ($to[1] - $from[1]) * $k / 12))
                Start-Sleep -Milliseconds 60
            }
            Start-Sleep -Milliseconds 700
        }
        'wait' { Start-Sleep -Milliseconds ([int]$arg) }
        'shot' {
            $bmp = New-Object System.Drawing.Bitmap $Width, $Height
            $g = [System.Drawing.Graphics]::FromImage($bmp)
            $g.CopyFromScreen(0, 0, 0, 0, $bmp.Size)
            $bmp.Save("$OutDir\$arg.png", [System.Drawing.Imaging.ImageFormat]::Png)
            $g.Dispose(); $bmp.Dispose()
        }
        default { Write-Host "unknown step: $line" }
    }
}
Mouse $LEFTUP
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
Stop-Transcript | Out-Null
'done' | Set-Content "$OutDir\done"
