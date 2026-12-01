# Alpha criterion 6 with NVDA itself: runs the portable NVDA (a test tool in the VM, not part of
# Taco; NVDA is GPL) with the silent speech synthesizer and its log at the input/output level, so
# that everything it would have said is in the log, then drives the editor through the four
# actions (open a file, move through it, read a diagnostic at the caret, accept a completion) with
# the keyboard. Output: C:\taco\nvda-speech.txt (what NVDA said, per stage), C:\taco\nvda.log,
# C:\taco\nvda-run.txt (the stages and their times).
#
# Needs C:\taco\nvda-portable\nvda.exe (made once with
# `nvda_<version>.exe --create-portable-silent --portable-path=C:\taco\nvda-portable`, see
# docs/accessibility.md, "NVDA in the VM") and the project in C:\taco\acc2\demo.
$ErrorActionPreference = 'Continue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Windows.Forms
$run = 'C:\taco\nvda-run.txt'
$log = 'C:\taco\nvda.log'
$speech = 'C:\taco\nvda-speech.txt'
$cfg = 'C:\taco\nvda-cfg'
Remove-Item $run, $log, $speech -ErrorAction SilentlyContinue
function Say($t) { "$((Get-Date).ToString('HH:mm:ss')) $t" | Add-Content $run }
function Keys($k, $ms = 1400) { [System.Windows.Forms.SendKeys]::SendWait($k); Start-Sleep -Milliseconds $ms }

if (-not (Test-Path 'C:\taco\nvda-portable\nvda.exe')) { 'ERROR: no portable NVDA in C:\taco\nvda-portable' | Set-Content $run; exit 1 }
Get-Process nvda -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item $cfg -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $cfg | Out-Null
@'
schemaVersion = 2
[general]
  showWelcomeDialogAtStartup = False
  askToExit = False
  loggingLevel = IO
[speech]
  synth = silence
[update]
  autoCheck = False
  startupNotification = False
'@ | Set-Content -Path "$cfg\nvda.ini" -Encoding ASCII

Start-Process 'C:\taco\nvda-portable\nvda.exe' -ArgumentList "--config-path=$cfg", '--log-level=12', "--log-file=$log", '--minimal', '--disable-addons'
Start-Sleep -Seconds 12
Say "nvda started: $([bool](Get-Process nvda -ErrorAction SilentlyContinue))"

Start-Process 'C:\taco\taco.exe' -ArgumentList 'C:\taco\acc2\demo'
Start-Sleep -Seconds 10
$p = Get-Process taco -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { Say 'ERROR: taco did not start'; exit 1 }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
$root.SetFocus()
Start-Sleep -Seconds 2

Say 'STAGE 1 open a file: Ctrl+P, type main, Enter'
Keys '^p' 2000
Keys 'main' 1500
Keys '{ENTER}' 2500
Say 'STAGE 2 move through the file: Down, Down, Ctrl+Right, Left, Up, End, Home'
Keys '^{HOME}'
Keys '{DOWN}'
Keys '{DOWN}'
Keys '{UP}'
Keys '{END}'
Keys '{HOME}'
Keys '^{RIGHT}'
Keys '^{RIGHT}'
Keys '{LEFT}'
Keys '+{RIGHT}'
Keys '+{END}'
Say 'STAGE 3 a diagnostic at the caret: open lib.rs, type a FIXME, Ctrl+Shift+M, Escape, move onto it'
Keys '^p' 2000
Keys 'lib' 1500
Keys '{ENTER}' 2500
Keys '^{END}'
Keys '// FIXME now' 1500
Keys '^+m' 3000
Keys '{ESC}' 1500
Keys '{HOME}'
Keys '{RIGHT}'
Keys '{RIGHT}'
Keys '{RIGHT}' 3000
Keys '{UP}'
Keys '{DOWN}' 2500
Say 'STAGE 4 a completion: Ctrl+End, Enter, pri, Down, Up, Enter'
Keys '^{END}'
Keys '{ENTER}'
Keys 'pri' 3000
Keys '{DOWN}' 2000
Keys '{UP}' 2000
Keys '{ENTER}' 2500
Say 'STAGE 5 the palette and back: Ctrl+Shift+P, Escape'
Keys '^+p' 2000
Keys '{ESC}' 2000
Say 'STAGE 6 F6 through the regions'
Keys '{F6}' 2000
Keys '{F6}' 2000
Keys '{F6}' 2000
Say 'done'

Stop-Process -Name taco -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 2
Stop-Process -Name nvda -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

# What NVDA said, per stage: the speech entries of the log, with the stage markers of the run.
$stages = @(Get-Content $run | Where-Object { $_ -match '^\d\d:\d\d:\d\d STAGE ' } | ForEach-Object { [pscustomobject]@{ At = $_.Substring(0, 8); Name = $_.Substring(9) } })
$text = if (Test-Path $log) { Get-Content $log -Raw } else { '' }
$entries = [regex]::Matches($text, '(?m)^IO - speech\.speech\.speak \((\d\d:\d\d:\d\d)\.\d+\) - [^\r\n]+\r?\nSpeaking (\[.*\])')
"entries: $($entries.Count)" | Set-Content $speech
foreach ($m in $entries) {
    $at = $m.Groups[1].Value
    $stage = ($stages | Where-Object { $_.At -le $at } | Select-Object -Last 1).Name
    "$at [$stage] $($m.Groups[2].Value)" | Add-Content $speech
}
