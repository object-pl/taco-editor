# Checks File: Open folder..., the recent folders and auto save in the real Taco window in the
# interactive session of the test VM: the system folder dialog, the folder list across restarts and
# the files that auto save writes. Taco is the build with the automation endpoint: keys and text go
# to it through that endpoint (SendKeys does not reach the right window reliably in this session),
# the system dialog is driven and the window is read through UI Automation.
# The result goes to C:\taco\folders-check.txt, one `check: <what>: True|False` line per check.
# Fake data only: the folders are C:\taco\fold\a and C:\taco\fold\b.
$ErrorActionPreference = 'Continue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Windows.Forms
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetForegroundWindow(System.IntPtr h);' -Name Focus -Namespace Win32 -ErrorAction SilentlyContinue
$out = 'C:\taco\folders-check.txt'
$base = 'C:\taco\fold'
$cfg = "$base\cfg"
$a = "$base\a"
$b = "$base\b"
$token = 'folders-check-token'
$script:rid = 0
Remove-Item $out -ErrorAction SilentlyContinue

function Say($text) { $text | Add-Content $out }
function Check($what, $ok) { Say "check: ${what}: $([bool]$ok)" }
function Dump($root) {
    $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($e in $all) {
        $v = ''
        $vp = $null
        if ($e.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) { $v = $vp.Current.Value }
        '{0}|{1}|{2}' -f $e.Current.ControlType.ProgrammaticName, $e.Current.Name, $v
    }
}
# The window is read through the automation endpoint, not UI Automation: a UI Automation client on the
# Taco window leaves the system folder dialog unable to close (seen in the VM), and the endpoint shows the
# same accessibility tree. A pattern is `*Type|name|*` as before; the name may have wildcards.
function Has($pattern) {
    $parts = $pattern.TrimStart('*').Split('|')
    $role = @{ Button = 'button'; TreeItem = 'treeitem'; TabItem = 'tab' }[$parts[0]]
    $name = if ($parts.Count -gt 1) { $parts[1] } else { '*' }
    $reply = Rpc '"op":"tree"' | ConvertFrom-Json
    [bool](@($reply.result.nodes) | Where-Object { ($_.role -replace '[ _-]', '').ToLower() -eq $role -and (($name -eq '*') -or ($_.label -like $name)) })
}
function WaitFor($pattern, $s) {
    for ($i = 0; $i -lt $s * 2; $i++) { if (Has $pattern) { return $true }; Start-Sleep -Milliseconds 500 }
    return $false
}
function Press($e) {
    $p = $null
    if ($e.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke(); return }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$p)) { $p.Select(); return }
}
function Find($root, $name) {
    $cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $name)
    $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond)
}
function Window {
    $script:proc.Refresh()
    if ($script:proc.HasExited -or $script:proc.MainWindowHandle -eq 0) { return $null }
    [System.Windows.Automation.AutomationElement]::FromHandle($script:proc.MainWindowHandle)
}
function Read-File($path) { if (Test-Path $path) { [System.IO.File]::ReadAllText($path) } else { '' } }

# One request to the automation endpoint of the running Taco; returns the answer line.
function J($s) { ($s | ConvertTo-Json -Compress) }
function Rpc($fragment) {
    $script:rid++
    $client = New-Object System.Net.Sockets.TcpClient('127.0.0.1', 7878)
    $stream = $client.GetStream()
    $writer = New-Object System.IO.StreamWriter($stream)
    $writer.AutoFlush = $true
    $reader = New-Object System.IO.StreamReader($stream)
    $writer.WriteLine('{"token":' + (J $token) + ',"id":' + $script:rid + ',' + $fragment + '}')
    $line = $reader.ReadLine()
    $client.Close()
    if ($line -notmatch '"ok":true') { Say "rpc failed: $line" }
    $line
}
function AKey($keys) { [void](Rpc ('"op":"key","keys":' + (J $keys))); Start-Sleep -Milliseconds 300 }
function AText($text) { [void](Rpc ('"op":"text","text":' + (J $text))); Start-Sleep -Milliseconds 300 }
function AAct($role, $label, $kind) { [void](Rpc ('"op":"action","role":' + (J $role) + ',"label":' + (J $label) + ',"kind":' + (J $kind))); Start-Sleep -Milliseconds 400 }

function Start-Taco($folders) {
    $env:TACO_CONFIG_DIR = $cfg
    $env:TACO_AUTOMATION = '127.0.0.1:7878'
    $env:TACO_AUTOMATION_TOKEN = $token
    # The working directory is a folder that is not a project: the editor must not open it.
    $arguments = @{ FilePath = 'C:\taco\taco.exe'; WorkingDirectory = 'C:\Windows\System32'; PassThru = $true }
    if ($folders) { $arguments.ArgumentList = @($folders | ForEach-Object { "`"$_`"" }) }
    $script:proc = Start-Process @arguments
    for ($i = 0; $i -lt 60; $i++) {
        $script:proc.Refresh()
        if ($script:proc.MainWindowHandle -ne 0) { break }
        Start-Sleep -Milliseconds 500
    }
    Start-Sleep -Seconds 3
}
function Stop-Taco {
    if ($script:proc -and -not $script:proc.HasExited) { Stop-Process -Id $script:proc.Id -Force }
    Start-Sleep -Milliseconds 800
}
function Dialog {
    $cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, 'Open folder')
    [System.Windows.Automation.AutomationElement]::RootElement.FindFirst([System.Windows.Automation.TreeScope]::Children, $cond)
}
function WaitDialog {
    $d = $null
    for ($i = 0; $i -lt 40 -and -not $d; $i++) { $d = Dialog; if (-not $d) { Start-Sleep -Milliseconds 250 } }
    $d
}
# Types a path into the dialog's Folder box and presses Select Folder, through UI Automation.
function Choose-Folder($dialog, $path) {
    # The dialog fills its folder view first; a press before that is lost.
    Start-Sleep -Seconds 2
    for ($i = 0; $i -lt 20 -and -not (Find $dialog 'Select Folder'); $i++) { Start-Sleep -Milliseconds 500; $dialog = Dialog }
    # The folder view lists its items as edits too; the box is the one named Folder:.
    $isEdit = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Edit)
    $isBox = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, 'Folder:')
    $edit = $dialog.FindFirst([System.Windows.Automation.TreeScope]::Descendants, (New-Object System.Windows.Automation.AndCondition($isEdit, $isBox)))
    $vp = $null
    $set = $edit -and $edit.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)
    if ($set) { $vp.SetValue($path) }
    Start-Sleep -Milliseconds 400
    $select = Find $dialog 'Select Folder'
    Say "dialog: edit found $([bool]$edit), value set $([bool]$set), read back [$($vp.Current.Value)], button found $([bool]$select), button enabled $($select.Current.IsEnabled)"
    if ($select) { Press $select }
    Start-Sleep -Seconds 1
    if ((Dialog) -ne $null) {
        # After a UI Automation client has read the Taco window the dialog ignores Invoke; Enter on the
        # Folder box does what the button does.
        $handle = [System.IntPtr]($dialog.Current.NativeWindowHandle)
        [void][Win32.Focus]::SetForegroundWindow($handle)
        Start-Sleep -Milliseconds 600
        [System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
        Say "dialog: Enter sent after Invoke did not close it"
        Start-Sleep -Seconds 1
    }
}
function Open-Folder-By-Chord($path) {
    AKey 'ctrl-k'
    AKey 'ctrl-o'
    $d = WaitDialog
    if (-not $d) {
        # Say which half failed: the button does what the keys should have done.
        AAct 'button' 'Open folder...' 'click'
        $d = WaitDialog
    }
    if ($d) { Choose-Folder $d $path }
    $d
}

# ---- the folders ----
Get-Process taco -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item -Recurse -Force $base -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $cfg, $a, $b | Out-Null
[System.IO.File]::WriteAllText("$a\README.md", "# A`r`n")
[System.IO.File]::WriteAllText("$b\notes.md", "# Notes`r`n")

# ---- 1. no argument and nothing remembered: an empty window, not the working directory ----
Start-Taco $null
Check 'empty window: Open folder button' (Has '*Button|Open folder...|*')
Check 'empty window: no file tree of the working directory' (-not (Has '*TreeItem|*'))

# ---- 2. Open folder... through the keys and the system dialog ----
AKey 'ctrl-k'
AKey 'ctrl-o'
$dialog = WaitDialog
Check 'Ctrl+K Ctrl+O opens the system folder dialog' ($dialog -ne $null)
if (-not $dialog) {
    AAct 'button' 'Open folder...' 'click'
    $dialog = WaitDialog
    Check 'the Open folder... button opens the system folder dialog' ($dialog -ne $null)
}
$script:proc.Refresh()
Check 'the window keeps responding while the dialog is open' ($script:proc.Responding)
Check 'the application still answers its automation endpoint while the dialog is open' ((Rpc '"op":"hello"') -match '"ok":true')
if ($dialog) { Choose-Folder $dialog $a }
Check 'the folder from the dialog opens as a workspace' (WaitFor '*TreeItem|README.md|*' 15)
Check 'the dialog is gone' ((Dialog) -eq $null)
Check 'state.toml remembers the folder' ((Read-File "$cfg\state.toml") -match 'fold\\+a')

# ---- 3. a second folder: it is added as a workspace and switched to ----
$dialog = Open-Folder-By-Chord $b
Check 'the second folder opens and is the active one' (WaitFor '*TreeItem|notes.md|*' 15)
Check 'the first folder is not in the tree any more' (-not (Has '*TreeItem|README.md|*'))
$state = Read-File "$cfg\state.toml"
Say "state.toml: $state"
# The TOML string may be basic ("C:\\taco...") or literal ('C:\taco...'); either way the first entry ends in b.
Check 'state.toml lists the new folder first' ($state -match 'recent = \[.[^"'']*\\+b[''"]')

# ---- 4. the list survives a restart; no argument opens the last folder ----
Stop-Taco
Start-Taco $null
Check 'restart without arguments opens the last folder' (WaitFor '*TreeItem|notes.md|*' 15)
Check 'the working directory was not opened' (-not (Has '*TreeItem|*System32*'))

# ---- 5. the last folder is gone: an empty window with the list ----
Stop-Taco
Rename-Item $b "$base\b-moved"
Start-Taco $null
Check 'last folder gone: the window is empty with the open button' (WaitFor '*Button|Open folder...|*' 10)
Check 'last folder gone: the older folder is listed' (Has '*Button|*fold*\a|*')
AAct 'button' $a 'click'
Check 'a folder of the list opens' (WaitFor '*TreeItem|README.md|*' 15)

# ---- 6. auto save ----
AAct 'tree item' 'README.md' 'click'
Check 'README.md opens in a tab' (WaitFor '*TabItem|README.md|*' 10)
AAct 'multiline text input' 'README.md' 'focus'
AKey 'ctrl-home'
AText 'hello '
Start-Sleep -Milliseconds 300
Check 'typing alone does not write the file at once' ((Read-File "$a\README.md") -eq "# A`r`n")
Start-Sleep -Milliseconds 2200
$saved = Read-File "$a\README.md"
Say "README.md after the pause: [$saved]"
Check 'auto save wrote the file about a second after the last key' ($saved -like 'hello # A*')
$stamp = (Get-Item "$a\README.md").LastWriteTimeUtc
Start-Sleep -Seconds 5
Check 'no save loop: the file is not written again while nothing changes' ((Get-Item "$a\README.md").LastWriteTimeUtc -eq $stamp)
Check 'the tab is not marked as changed on disk' (-not (Has '*TabItem|*changed on disk*'))

# Continuous typing writes nothing until it pauses.
$stamp = (Get-Item "$a\README.md").LastWriteTimeUtc
for ($i = 0; $i -lt 8; $i++) { AText 'x'; Start-Sleep -Milliseconds 300 }
Check 'no write while typing with pauses under a second' ((Get-Item "$a\README.md").LastWriteTimeUtc -eq $stamp)
Start-Sleep -Milliseconds 2200
Check 'the typed text is written after the pause' ((Read-File "$a\README.md") -like '*xxxxxxxx*')

# Losing the window focus saves at once.
AText 'y'
$notepad = Start-Process notepad -PassThru
Start-Sleep -Milliseconds 400
[void][Win32.Focus]::SetForegroundWindow($notepad.MainWindowHandle)
Start-Sleep -Milliseconds 700
Check 'losing the window focus saves at once' ((Read-File "$a\README.md") -like '*xxxxxxxxy*')
Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force

# A file that changed on disk is not written over.
AAct 'multiline text input' 'README.md' 'focus'
AText 'mine'
Start-Sleep -Milliseconds 300
[System.IO.File]::WriteAllText("$a\README.md", "# Theirs`r`n")
Check 'the buffer is marked as changed on disk' (WaitFor '*TabItem|*changed on disk*' 10)
Start-Sleep -Seconds 4
Check 'the changed file is not overwritten by auto save' ((Read-File "$a\README.md") -eq "# Theirs`r`n")
Check 'the mark stays' (Has '*TabItem|*changed on disk*')

# Closing the window saves. Take the disk's text first (Reload from disk through the palette).
AKey 'ctrl-shift-p'
AText 'reload from'
AKey 'enter'
Start-Sleep -Milliseconds 800
Check 'Reload from disk clears the mark' (-not (Has '*TabItem|*changed on disk*'))
AAct 'multiline text input' 'README.md' 'focus'
AKey 'ctrl-home'
AText 'closing '
$script:proc.CloseMainWindow() | Out-Null
$script:proc.WaitForExit(8000) | Out-Null
Check 'the window closed' ($script:proc.HasExited)
Check 'closing the window saved the file' ((Read-File "$a\README.md") -like 'closing *')
Say 'done'
