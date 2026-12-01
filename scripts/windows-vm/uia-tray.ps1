# Finds the Taco tray icon in the notification area of the interactive session of the test VM
# (in the overflow flyout if Windows put it there), presses it so that its menu opens, and lists
# the menu items. The result goes to C:\taco\uia-tray.txt; the caller takes the screenshot while
# the menu is open (the script waits 25 s before it returns).
$ErrorActionPreference = 'Continue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$out = 'C:\taco\uia-tray.txt'
Remove-Item $out -ErrorAction SilentlyContinue
$ae = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]

function ByName($root, $like) {
    $all = $root.FindAll($scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($e in $all) { if ($e.Current.Name -like $like) { return $e } }
    return $null
}

$desktop = $ae::RootElement
$icon = ByName $desktop 'Taco node*'
if (-not $icon) {
    # Windows 11 puts new icons in the overflow flyout: open it and look again.
    $chevron = ByName $desktop 'Show Hidden Icons*'
    if ($chevron) {
        $p = $null
        if ($chevron.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke() }
        Start-Sleep -Seconds 2
        $icon = ByName $desktop 'Taco node*'
    }
}
if (-not $icon) { 'icon: not found' | Add-Content $out; exit 1 }
"icon: $($icon.Current.Name)" | Add-Content $out
function FindMenu() {
    $cond = New-Object System.Windows.Automation.PropertyCondition($ae::ClassNameProperty, '#32768')
    return $desktop.FindFirst($scope::Children, $cond)
}
$p = $null
if ($icon.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke(); 'pressed: invoke' | Add-Content $out }
else { 'pressed: no invoke pattern' | Add-Content $out }
Start-Sleep -Seconds 3
$menu = FindMenu
if (-not $menu) {
    # The icon button did not open the menu: a right click on it does, as on a real desktop.
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -AssemblyName System.Drawing
    Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern void mouse_event(int f, int x, int y, int d, int e);' -Name Mouse -Namespace Win
    $r = $icon.Current.BoundingRectangle
    [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point([int]($r.X + $r.Width / 2), [int]($r.Y + $r.Height / 2))
    Start-Sleep -Milliseconds 300
    [Win.Mouse]::mouse_event(8, 0, 0, 0, 0)
    [Win.Mouse]::mouse_event(16, 0, 0, 0, 0)
    'pressed: right click' | Add-Content $out
    Start-Sleep -Seconds 2
    $menu = FindMenu
}
if ($menu) {
    $items = $menu.FindAll($scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($i in $items) { "menu: $($i.Current.Name)" | Add-Content $out }
} else { 'menu: not found' | Add-Content $out }
Start-Sleep -Seconds 22
