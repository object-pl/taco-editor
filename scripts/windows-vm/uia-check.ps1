# Reads the UI Automation tree of the running Taco gallery, presses the Save button through
# the Invoke pattern (an accessibility action, not a mouse click) and reads the tree again.
# Runs in the interactive session of the test VM; the result goes to C:\taco\uia.txt.
$ErrorActionPreference = 'Continue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$out = 'C:\taco\uia.txt'
Remove-Item $out -ErrorAction SilentlyContinue

function Dump($root) {
    $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($e in $all) {
        $v = ''
        $vp = $null
        if ($e.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) { $v = $vp.Current.Value }
        '{0}|{1}|{2}' -f $e.Current.ControlType.ProgrammaticName, $e.Current.Name, $v
    }
}

$p = Get-Process gallery -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'ERROR: no gallery process' | Set-Content $out; exit 1 }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
$before = @(Dump $root)
"nodes before: $($before.Count)" | Add-Content $out
$before | Add-Content $out

$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, 'Save')
$save = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond)
if ($save) {
    $pattern = $save.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
    $pattern.Invoke()
    Start-Sleep -Seconds 2
    $after = @(Dump $root)
    "invoked Save: status line now has 'Saved (not really)': $([bool]($after | Where-Object { $_ -like '*Saved (not really)*' }))" | Add-Content $out
} else {
    'ERROR: no Save button in the UIA tree' | Add-Content $out
}
'done' | Add-Content $out
