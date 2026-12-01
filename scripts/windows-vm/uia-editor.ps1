# Drives the running Taco editor through UI Automation in the interactive session of the test VM:
# reads the tree, opens a file from the tree, edits the file from outside, creates a file from
# outside, starts the terminal and uses the clipboard. The result goes to C:\taco\uia-editor.txt,
# one `check: <what>: True|False` line per check, after the dump of the first tree.
$ErrorActionPreference = 'Continue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Windows.Forms
$out = 'C:\taco\uia-editor.txt'
$project = 'C:\taco\project'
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
function Check($what, $ok) { "check: ${what}: $([bool]$ok)" | Add-Content $out }
function Find($root, $name) {
    $cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $name)
    $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond)
}
function Press($e) {
    $p = $null
    if ($e.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke(); return 'invoke' }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$p)) { $p.Select(); return 'select' }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$p)) { $p.Toggle(); return 'toggle' }
    return 'none'
}
function Has($root, $pattern) { [bool](@(Dump $root) | Where-Object { $_ -like $pattern }) }
# Waits up to $s seconds for a line of the tree matching $pattern.
function WaitFor($root, $pattern, $s) {
    for ($i = 0; $i -lt $s * 2; $i++) { if (Has $root $pattern) { return $true }; Start-Sleep -Milliseconds 500 }
    return $false
}

$p = Get-Process taco -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'ERROR: no taco process' | Set-Content $out; exit 1 }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
$first = @(Dump $root)
"nodes: $($first.Count)" | Add-Content $out
$first | Add-Content $out

Check 'tree item README.md' (Has $root '*TreeItem|README.md|*')
Check 'button Minimize' (Has $root '*Button|Minimize|*')
Check 'button Maximize' (Has $root '*Button|Maximize|*')
Check 'button Close' (Has $root '*Button|Close|*')
Check 'image Taco' (Has $root '*Image|Taco|*')

# The window buttons act on the window: Maximize changes to Restore and back.
$max = Find $root 'Maximize'
if ($max) {
    "pressed Maximize with: $(Press $max)" | Add-Content $out
    Check 'Maximize turns into Restore' (WaitFor $root '*Button|Restore|*' 6)
    $res = Find $root 'Restore'
    if ($res) { "pressed Restore with: $(Press $res)" | Add-Content $out }
    Check 'Restore turns into Maximize' (WaitFor $root '*Button|Maximize|*' 6)
}

# A real pointer: with the File menu open, moving over View opens the View menu without a click.
function CentreOf($e) {
    $r = $e.Current.BoundingRectangle
    @([int]($r.X + $r.Width / 2), [int]($r.Y + $r.Height / 2))
}
$fileButton = Find $root 'File'
$viewButton = Find $root 'View'
if ($fileButton -and $viewButton) {
    $c = CentreOf $fileButton
    [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point($c[0], $c[1])
    Start-Sleep -Milliseconds 300
    Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, System.UIntPtr e);' -Name Mouse -Namespace Win32 -ErrorAction SilentlyContinue
    [Win32.Mouse]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [Win32.Mouse]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Check 'a click on File opens the File menu' (WaitFor $root '*Menu|File|*' 6)
    $c = CentreOf $viewButton
    [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point(($c[0] - 3), $c[1])
    Start-Sleep -Milliseconds 200
    [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point($c[0], $c[1])
    Check 'hovering View switches to the View menu' (WaitFor $root '*Menu|View|*' 6)
    Check 'the File menu is gone' (-not (Has $root '*Menu|File|*'))
    Add-Type -AssemblyName System.Drawing
    $bmp = New-Object System.Drawing.Bitmap ([System.Windows.Forms.Screen]::PrimaryScreen.Bounds.Width), ([System.Windows.Forms.Screen]::PrimaryScreen.Bounds.Height)
    [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen(0, 0, 0, 0, $bmp.Size)
    $bmp.Save('C:\taco\menu-hover.png')
    [System.Windows.Forms.SendKeys]::SendWait('{ESC}')
    Check 'Escape closes the menu' (-not (WaitFor $root '*Menu|View|*' 2))
}
Check 'tree item src' (Has $root '*TreeItem|src|*')
Check 'button File' (Has $root '*Button|File|*')

# Open a file from the tree.
$item = Find $root 'README.md'
if ($item) { "pressed README.md with: $(Press $item)" | Add-Content $out }
Check 'tab README.md after opening' (WaitFor $root '*TabItem|README.md|*' 6)
Check 'editor shows the first line' (WaitFor $root '*|*README.md|# Demo*' 6)

# A change from outside reaches the open buffer.
Set-Content -Path "$project\README.md" -Value '# Changed outside'
Check 'external change reloads the open file' (WaitFor $root '*|*README.md|# Changed outside*' 10)

# A new file from outside shows in the tree.
Set-Content -Path "$project\notes.md" -Value '# Notes'
Check 'external new file appears in the tree' (WaitFor $root '*TreeItem|notes.md|*' 10)

# The clipboard: paste from the system, then copy to the system.
$editor = @($root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition) |
    Where-Object { $_.Current.Name -like '*README.md' -and $_.Current.ControlType.ProgrammaticName -like '*Edit*' })[0]
if ($editor) {
    $editor.SetFocus()
    Start-Sleep -Milliseconds 500
    Set-Clipboard -Value 'from-the-system-clipboard '
    [System.Windows.Forms.SendKeys]::SendWait('^{HOME}')
    [System.Windows.Forms.SendKeys]::SendWait('^v')
    Check 'Ctrl+V pastes the system clipboard' (WaitFor $root '*|*README.md|from-the-system-clipboard*' 6)
    [System.Windows.Forms.SendKeys]::SendWait('^{HOME}+{END}^c')
    Start-Sleep -Seconds 1
    $clip = Get-Clipboard -Raw
    "clipboard after Ctrl+C: [$clip]" | Add-Content $out
    Check 'Ctrl+C reaches the system clipboard' ($clip -like 'from-the-system-clipboard*')

    # Word keys through the real keyboard path: Ctrl+Delete deletes the word to the right.
    Set-Clipboard -Value 'alpha beta gamma'
    [System.Windows.Forms.SendKeys]::SendWait('^{HOME}')
    [System.Windows.Forms.SendKeys]::SendWait('+{END}')
    [System.Windows.Forms.SendKeys]::SendWait('^v')
    Check 'the line is "alpha beta gamma"' (WaitFor $root '*|*README.md|alpha beta gamma*' 6)
    [System.Windows.Forms.SendKeys]::SendWait('^{HOME}')
    [System.Windows.Forms.SendKeys]::SendWait('^{DEL}')
    Check 'Ctrl+Delete deletes a word to the right' (WaitFor $root '*|*README.md| beta gamma*' 6)
    [System.Windows.Forms.SendKeys]::SendWait('^{RIGHT}^{BS}')
    Check 'Ctrl+Right and Ctrl+Backspace delete a word to the left' (WaitFor $root '*|*README.md|  gamma*' 6)
    # The older clipboard keys.
    [System.Windows.Forms.SendKeys]::SendWait('^{HOME}+{END}^{INS}')
    Start-Sleep -Milliseconds 800
    Check 'Ctrl+Insert copies' ((Get-Clipboard -Raw) -like '  gamma*')
    Set-Clipboard -Value 'X'
    [System.Windows.Forms.SendKeys]::SendWait('+{INS}')
    Check 'Shift+Insert pastes over the selection' (WaitFor $root '*|*README.md|X*' 6)
    [System.Windows.Forms.SendKeys]::SendWait('+{HOME}+{DEL}')
    Check 'Shift+Delete cuts' (WaitFor $root '*|*README.md|' 6)
} else {
    'ERROR: no editor element' | Add-Content $out
}

# The terminal: ConPTY running PowerShell in the project folder.
$term = Find $root 'Terminal'
if ($term) { "pressed Terminal with: $(Press $term)" | Add-Content $out }
Check 'terminal shows a prompt in the project folder' (WaitFor $root '*Terminal|*PS C:\taco\project>*' 25)
'done' | Add-Content $out
