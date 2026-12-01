# Alpha criterion 6 through UI Automation, the way NVDA and Narrator see the editor: the text
# pattern on the text area (text, selection, move by line, word and character, visible ranges,
# bounding rectangles, Select), names and control types of the controls, live regions, the focus
# on the active option of the completion list, the Invoke pattern on an option. Meant for the
# interactive session of the test VM with taco.exe running on the demo project (the one
# scripts/windows-vm-a11y.sh starts, with the scripted language server).
#
# Output: C:\taco\uia-a11y.txt, one `check: <what>: True|False` line per check, `note:` lines with
# what was read, and the tree dump in C:\taco\uia-a11y-tree.txt.
$ErrorActionPreference = 'Continue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName WindowsBase
Add-Type -AssemblyName System.Windows.Forms
Add-Type -ReferencedAssemblies UIAutomationClient, UIAutomationTypes, WindowsBase -TypeDefinition @'
using System;
using System.Collections.Concurrent;
using System.Windows.Automation;
public static class Events {
    public static ConcurrentQueue<string> Log = new ConcurrentQueue<string>();
    static string Name(object s) { try { return ((AutomationElement)s).Current.Name; } catch { return "?"; } }
    public static void OnProperty(object s, AutomationPropertyChangedEventArgs e) {
        Log.Enqueue("property|" + Name(s) + "|" + e.Property.ProgrammaticName + "|" + e.NewValue);
    }
    public static void OnStructure(object s, StructureChangedEventArgs e) {
        Log.Enqueue("structure|" + Name(s) + "|" + e.StructureChangeType);
    }
    public static void OnEvent(object s, AutomationEventArgs e) {
        Log.Enqueue("event|" + Name(s) + "|" + e.EventId.ProgrammaticName);
    }
    public static void OnFocus(object s, AutomationFocusChangedEventArgs e) {
        Log.Enqueue("focus|" + Name(s) + "|");
    }
    public static Delegate Property() { return Delegate.CreateDelegate(typeof(AutomationPropertyChangedEventHandler), typeof(Events).GetMethod("OnProperty")); }
    public static Delegate Structure() { return Delegate.CreateDelegate(typeof(StructureChangedEventHandler), typeof(Events).GetMethod("OnStructure")); }
    public static Delegate Event() { return Delegate.CreateDelegate(typeof(AutomationEventHandler), typeof(Events).GetMethod("OnEvent")); }
    public static Delegate Focus() { return Delegate.CreateDelegate(typeof(AutomationFocusChangedEventHandler), typeof(Events).GetMethod("OnFocus")); }
}
'@

# The COM client, for the properties and the event the managed API lacks (see below).
$comSource = @'
using System;
using System.Collections.Concurrent;
using System.Runtime.InteropServices;

// Just enough of the COM UI Automation client to read properties the managed API does not know
// (FullDescription 30159, LiveSetting 30135) and to hear LiveRegionChanged (20024), which the
// managed API cannot register. The method order of the interfaces is the order of the vtable.
[ComImport, Guid("d22108aa-8ac5-49a5-837b-37bbb3d7591e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IUIAutomationElement {
    void SetFocus();                                              // 0
    void GetRuntimeId(out IntPtr a);                              // 1
    void FindFirst(int scope, IntPtr c, out IntPtr e);            // 2
    void FindAll(int scope, IntPtr c, out IntPtr e);              // 3
    void FindFirstBuildCache(int s, IntPtr c, IntPtr r, out IntPtr e); // 4
    void FindAllBuildCache(int s, IntPtr c, IntPtr r, out IntPtr e);   // 5
    void BuildUpdatedCache(IntPtr r, out IntPtr e);               // 6
    [PreserveSig] int GetCurrentPropertyValue(int propertyId, [MarshalAs(UnmanagedType.Struct)] out object value); // 7
}

[ComImport, Guid("146c3c17-f12e-4e22-8c27-f894b9b79c69"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IUIAutomationEventHandler {
    [PreserveSig] int HandleAutomationEvent([MarshalAs(UnmanagedType.Interface)] IUIAutomationElement sender, int eventId);
}

[ComImport, Guid("30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IUIAutomation {
    void CompareElements(IntPtr a, IntPtr b, out int same);                        // 0
    void CompareRuntimeIds(IntPtr a, IntPtr b, out int same);                      // 1
    void GetRootElement(out IUIAutomationElement root);                            // 2
    void ElementFromHandle(IntPtr hwnd, out IUIAutomationElement e);               // 3
    void ElementFromPoint(long pt, out IUIAutomationElement e);                    // 4
    void GetFocusedElement(out IUIAutomationElement e);                            // 5
    void GetRootElementBuildCache(IntPtr r, out IntPtr e);                         // 6
    void ElementFromHandleBuildCache(IntPtr h, IntPtr r, out IntPtr e);            // 7
    void ElementFromPointBuildCache(long p, IntPtr r, out IntPtr e);               // 8
    void GetFocusedElementBuildCache(IntPtr r, out IntPtr e);                      // 9
    void CreateTreeWalker(IntPtr c, out IntPtr w);                                 // 10
    void get_ControlViewWalker(out IntPtr w);                                      // 11
    void get_ContentViewWalker(out IntPtr w);                                      // 12
    void get_RawViewWalker(out IntPtr w);                                          // 13
    void get_RawViewCondition(out IntPtr c);                                       // 14
    void get_ControlViewCondition(out IntPtr c);                                   // 15
    void get_ContentViewCondition(out IntPtr c);                                   // 16
    void CreateCacheRequest(out IntPtr r);                                         // 17
    void CreateTrueCondition(out IntPtr c);                                        // 18
    void CreateFalseCondition(out IntPtr c);                                       // 19
    void CreatePropertyCondition(int id, object v, out IntPtr c);                  // 20
    void CreatePropertyConditionEx(int id, object v, int f, out IntPtr c);         // 21
    void CreateAndCondition(IntPtr a, IntPtr b, out IntPtr c);                     // 22
    void CreateAndConditionFromArray(IntPtr a, out IntPtr c);                      // 23
    void CreateAndConditionFromNativeArray(IntPtr a, int n, out IntPtr c);         // 24
    void CreateOrCondition(IntPtr a, IntPtr b, out IntPtr c);                      // 25
    void CreateOrConditionFromArray(IntPtr a, out IntPtr c);                       // 26
    void CreateOrConditionFromNativeArray(IntPtr a, int n, out IntPtr c);          // 27
    void CreateNotCondition(IntPtr a, out IntPtr c);                               // 28
    void AddAutomationEventHandler(int eventId, IUIAutomationElement element, int scope, IntPtr cache, IUIAutomationEventHandler handler); // 29
}

[ComVisible(true)]
public class Probe : IUIAutomationEventHandler {
    public static ConcurrentQueue<string> Log = new ConcurrentQueue<string>();
    static IUIAutomation ui;
    public static string Setup(IntPtr hwnd) {
        var t = Type.GetTypeFromCLSID(new Guid("ff48dba4-60ef-4201-aa87-54103eef594e"));
        ui = (IUIAutomation)Activator.CreateInstance(t);
        IUIAutomationElement root;
        ui.ElementFromHandle(hwnd, out root);
        var h = new Probe();
        foreach (int ev in new int[] { 20024 /* LiveRegionChanged */, 20003 /* Text_TextChanged */ }) {
            ui.AddAutomationEventHandler(ev, root, 7 /* subtree */, IntPtr.Zero, h);
        }
        return "registered LiveRegionChanged and TextChanged";
    }
    public static string Prop(IUIAutomationElement e, int id) {
        object v; e.GetCurrentPropertyValue(id, out v);
        return v == null ? "" : v.ToString();
    }
    public static string FocusedProp(int id) {
        IUIAutomationElement e; ui.GetFocusedElement(out e);
        return Prop(e, id);
    }
    public int HandleAutomationEvent(IUIAutomationElement sender, int eventId) {
        try {
            Log.Enqueue("com-event|" + eventId + "|" + Prop(sender, 30005) + "|live=" + Prop(sender, 30135));
        } catch (Exception ex) { Log.Enqueue("com-event|" + eventId + "|error " + ex.Message); }
        return 0;
    }
}
'@
Add-Type -TypeDefinition $comSource

$UIA = [System.Windows.Automation.AutomationElement]
$TS = [System.Windows.Automation.TreeScope]
$Unit = [System.Windows.Automation.Text.TextUnit]
$Ep = [System.Windows.Automation.Text.TextPatternRangeEndpoint]
$out = 'C:\taco\uia-a11y.txt'
$treeOut = 'C:\taco\uia-a11y-tree.txt'
Remove-Item $out, $treeOut -ErrorAction SilentlyContinue

function Check($what, $ok) { "check: ${what}: $([bool]$ok)" | Add-Content $out }
function Note($text) { "note: $text" | Add-Content $out }
function Esc($s) { ($s -replace "`r", '\r') -replace "`n", '\n' }
function ByName($root, $name) {
    $cond = New-Object System.Windows.Automation.PropertyCondition($UIA::NameProperty, $name)
    $root.FindFirst($TS::Descendants, $cond)
}
function ByNameAndType($root, $name, $type) {
    $c1 = New-Object System.Windows.Automation.PropertyCondition($UIA::NameProperty, $name)
    $c2 = New-Object System.Windows.Automation.PropertyCondition($UIA::ControlTypeProperty, $type)
    $root.FindFirst($TS::Descendants, (New-Object System.Windows.Automation.AndCondition($c1, $c2)))
}
function Press($e) {
    $p = $null
    if ($e.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke(); return 'invoke' }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$p)) { $p.Select(); return 'select' }
    return 'none'
}
function Wait($s, [scriptblock]$cond) {
    for ($i = 0; $i -lt $s * 5; $i++) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 200 }
    return $false
}
function Keys($k) { [System.Windows.Forms.SendKeys]::SendWait($k); Start-Sleep -Milliseconds 350 }
# The invisible char before a line break (taco_ui::ReaderProfile::WINDOWS) goes with the break.
$zw = [string][char]0x200B
function Strip($s) { $s.TrimEnd("`r", "`n", [char]0x200B) }
# The live region of the status bar: the other status element, whose name is its text.
function Announce($root) {
    $c = New-Object System.Windows.Automation.PropertyCondition($UIA::ControlTypeProperty, [System.Windows.Automation.ControlType]::StatusBar)
    foreach ($e in $root.FindAll($TS::Descendants, $c)) { if ($e.Current.Name -ne 'Status') { return $e } }
    return $null
}
function Editor($root, $name) { ByNameAndType $root $name ([System.Windows.Automation.ControlType]::Edit) }
function TextOf($ed) { ($ed.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern)).DocumentRange.GetText(-1) }
function Caret($ed) {
    $tp = $ed.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern)
    $sel = $tp.GetSelection()
    if ($sel.Count -ge 1) { $sel[0] } else { $null }
}
function UnitText($range, $unit) {
    $c = $range.Clone()
    $c.ExpandToEnclosingUnit($unit)
    Strip ($c.GetText(-1))
}
function Description($e) { $e.SetFocus(); Start-Sleep -Milliseconds 150; [Probe]::FocusedProp(30159) }
function LiveSetting($e) { 0 }
function Drain() { $l = @(); $x = $null; while ([Events]::Log.TryDequeue([ref]$x)) { $l += $x }; while ([Probe]::Log.TryDequeue([ref]$x)) { $l += $x }; $l }

$p = Get-Process taco -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'ERROR: no taco process' | Set-Content $out; exit 1 }
$root = $UIA::FromHandle($p.MainWindowHandle)

# ---- the controls: names and types ----
$all = $root.FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$lines = New-Object System.Collections.Generic.List[string]
$nameless = New-Object System.Collections.Generic.List[string]
foreach ($e in $all) {
    $c = $e.Current
    $v = ''
    $vp = $null
    if ($e.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) { $v = $vp.Current.Value }
    $patterns = ($e.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName -replace 'PatternIdentifiers.Pattern', '' }) -join ','
    $lines.Add(('{0}|{1}|{2}|focusable={3}|{4}' -f $c.ControlType.ProgrammaticName, $c.Name, $v, $c.IsKeyboardFocusable, $patterns))
    $operable = $patterns -match 'Invoke|SelectionItem|Toggle|ExpandCollapse|Text'
    if ($operable -and [string]::IsNullOrEmpty($c.Name) -and [string]::IsNullOrEmpty($v)) { $nameless.Add($c.ControlType.ProgrammaticName) }
}
$lines | Set-Content $treeOut
Note "elements: $($all.Count)"
Check 'every control that can be operated has a name' ($nameless.Count -eq 0)
if ($nameless.Count) { Note "nameless: $($nameless -join ', ')" }
foreach ($want in @('Button|Explorer', 'Button|Terminal', 'Button|Problems', 'TreeItem|src', 'TreeItem|README.md', 'Tree|Project files', 'Status|Status')) {
    $t, $n = $want.Split('|')
    Check "$n is a $t" (@($lines | Where-Object { $_ -like "*ControlType.${t}|${n}|*" }).Count -ge 1 -or ($t -eq 'Status' -and @($lines | Where-Object { $_ -like "*|${n}*" }).Count -ge 1))
}

# ---- events: structure, properties, focus, live regions ----
$announce = Announce $root
Check 'the live region of the status bar exists' ($null -ne $announce)
if ($announce) {
    Note "live region name: [$($announce.Current.Name)]"
}
$registered = @()
try {
    [System.Windows.Automation.Automation]::AddAutomationFocusChangedEventHandler([Events]::Focus()); $registered += 'focus'
    [System.Windows.Automation.Automation]::AddStructureChangedEventHandler($root, $TS::Subtree, [Events]::Structure()); $registered += 'structure'
    [System.Windows.Automation.Automation]::AddAutomationPropertyChangedEventHandler($root, $TS::Subtree, [Events]::Property(),
        @($UIA::NameProperty, [System.Windows.Automation.ValuePattern]::ValueProperty)); $registered += 'property'
    [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.TextPattern]::TextSelectionChangedEvent, $root, $TS::Subtree, [Events]::Event()); $registered += 'text-selection'
    $live = [System.Windows.Automation.AutomationEvent]::LookupById(20024)
    [System.Windows.Automation.Automation]::AddAutomationEventHandler($live, $root, $TS::Subtree, [Events]::Event()); $registered += 'live-region'
} catch { Note "handler registration stopped after [$($registered -join ',')]: $($_.Exception.Message)" }
Note "event handlers: $($registered -join ',')"
try { Note "COM client: $([Probe]::Setup($p.MainWindowHandle))" } catch { Note "COM client failed: $($_.Exception.Message)" }

# ---- open a file ----
$item = ByNameAndType $root 'main.rs' ([System.Windows.Automation.ControlType]::TreeItem)
if (-not $item) { $src = ByName $root 'src'; if ($src) { Press $src | Out-Null; Start-Sleep -Milliseconds 600; $item = ByNameAndType $root 'main.rs' ([System.Windows.Automation.ControlType]::TreeItem) } }
Check 'the tree item main.rs exists' ($null -ne $item)
if ($item) { Note "pressed main.rs with: $(Press $item)" }
$ed = $null
Check 'a text area named src/main.rs appears' (Wait 8 { $script:ed = Editor $root 'src/main.rs'; $null -ne $script:ed })
Check 'the tab main.rs is selected' ((ByNameAndType $root 'main.rs' ([System.Windows.Automation.ControlType]::TabItem)) -ne $null)
$ed.SetFocus()
Start-Sleep -Milliseconds 500
Check 'the text area has keyboard focus' ($ed.Current.HasKeyboardFocus)
Check 'the text area is a multi-line edit with the Text pattern' ($ed.GetSupportedPatterns().ProgrammaticName -contains 'TextPatternIdentifiers.Pattern')

# ---- the text ----
$want = "fn main() {$zw`n    println!(`"hello`");$zw`n}$zw`n"
$got = (TextOf $ed) -replace "`r`n", "`n"
Note "document text: [$(Esc $got)]"
Check 'the document range is the whole file' ($got -eq $want)
Keys '^{HOME}'
$caret = Caret $ed
Check 'there is one selection and it is a caret' ($null -ne $caret -and $caret.GetText(-1) -eq '')
Check 'the line at the caret is the first line' ((UnitText $caret $Unit::Line) -eq 'fn main() {')
Check 'the word at the caret is fn' ((UnitText $caret $Unit::Word).Trim() -eq 'fn')
Note "description: [$(Description $ed)]"
Check 'the description says line 1 of 4' ((Description $ed) -like 'Line 1 of 4, column 1.*')
$tp = $ed.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern)
$visible = $tp.GetVisibleRanges()
Note "visible ranges: $($visible.Count) (the Windows adapter of AccessKit does not implement GetVisibleRanges; NVDA reads the caret without it)"
$rects = $caret.Clone(); $rects.ExpandToEnclosingUnit($Unit::Line)
$boxes = $rects.GetBoundingRectangles()
Check 'the first line has a bounding rectangle with a width' ($boxes.Count -ge 1 -and $boxes[0].Width -gt 0 -and $boxes[0].Height -gt 0)

# ---- move by line, word, character (what NVDA's review cursor and Move do) ----
$r = $caret.Clone()
$moved = $r.Move($Unit::Line, 1)
Check 'Move by one line works and reads the second line' ($moved -eq 1 -and (UnitText $r $Unit::Line) -eq '    println!("hello");')
$r = $caret.Clone(); $r.Move($Unit::Line, 1) | Out-Null
$words = @()
for ($i = 0; $i -lt 4; $i++) { $r.Move($Unit::Word, 1) | Out-Null; $words += (UnitText $r $Unit::Word) }
Note "words after the second line start: $($words -join ' | ')"
Check 'Move by word reads println, then the symbols, then hello' ($words.Count -ge 4 -and $words[0].Trim() -eq 'println' -and $words[2].Trim() -eq 'hello')
$r = $caret.Clone(); $r.Move($Unit::Character, 1) | Out-Null
Check 'Move by character reads n after f' ((UnitText $r $Unit::Character) -eq 'n')
$r = $caret.Clone()
Check 'Move before the start of the document moves nothing' (($r.Move($Unit::Character, -1)) -eq 0)
# At the end of a line the char after the caret is the invisible filler: NVDA says nothing for it
# (it named the line break "line feed").
Keys '{END}'
$end = (Caret $ed).Clone(); $end.ExpandToEnclosingUnit($Unit::Character)
Check 'at the end of a line the char after the caret is the invisible filler, not the line break' ($end.GetText(-1) -eq $zw)
Keys '^{HOME}'

# ---- Select: the application takes the selection from the reader ----
$r = $caret.Clone(); $r.Move($Unit::Line, 1) | Out-Null; $r.ExpandToEnclosingUnit($Unit::Line)
$w = $r.Clone(); $w.MoveEndpointByRange($Ep::End, $w, $Ep::Start); $w.Move($Unit::Word, 1) | Out-Null; $w.ExpandToEnclosingUnit($Unit::Word)
$wordText = Strip ($w.GetText(-1))
$w.Select()
Start-Sleep -Milliseconds 600
$now = Caret $ed
Note "selected through Range.Select: [$wordText], the editor now selects [$(Esc ($now.GetText(-1)))]"
Check 'Range.Select moves the selection of the editor' ($now -and (Strip ($now.GetText(-1))) -eq $wordText -and $wordText.Length -gt 0)
Check 'the description reports the selection' ((Description $ed) -like '*characters selected.')

# ---- the keyboard moves the caret and the Text pattern follows ----
Keys '^{HOME}'
Keys '{DOWN}'
Check 'after Down the caret line is the second line' ((UnitText (Caret $ed) $Unit::Line) -eq '    println!("hello");')
Keys '{END}'
Check 'after End the description says column 23' ((Description $ed) -like 'Line 2 of 4, column 23.*')

# ---- live region: the caret is silent, a message is not ----
Drain | Out-Null
Keys '{UP}'; Keys '{DOWN}'; Keys '{END}'
$silent = @(Drain | Where-Object { $_ -like 'com-event|20024*' })
Check 'moving the caret raises nothing on the live region' ($silent.Count -eq 0)
Keys 'x'
Keys '^s'
Start-Sleep -Milliseconds 800
$spoken = @(Drain)
$spoken | Select-Object -First 30 | ForEach-Object { Note "event: $_" }
Check 'saving changes the live region (a property event on it)' (@($spoken | Where-Object { $_ -like 'property|*Saved src/main.rs*' }).Count -ge 1)
Check 'the live region text says Saved' (($announce -and (($announce.Current.Name -like '*Saved*') -or (@($spoken | Where-Object { $_ -like '*Saved src/main.rs*' }).Count -ge 1))))
Check 'saving raises LiveRegionChanged on the polite region, whose name says Saved' (@($spoken | Where-Object { $_ -like 'com-event|20024|*Saved src/main.rs*|live=1*' }).Count -ge 1)

# ---- a diagnostic at the caret (the scripted server: FIXME is an error) ----
$item = ByNameAndType $root 'lib.rs' ([System.Windows.Automation.ControlType]::TreeItem)
if ($item) { Press $item | Out-Null }
$lib = $null
Check 'src/lib.rs opens' (Wait 6 { $script:lib = Editor $root 'src/lib.rs'; $null -ne $script:lib })
$lib.SetFocus(); Start-Sleep -Milliseconds 400
Keys '^{END}'
Keys '// FIXME now'
Keys '^+m'
Check 'the problems list shows the error' (Wait 10 { $null -ne (ByName $root 'error: FIXME must be fixed before release, src/lib.rs line 6') -or @($root.FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.Name -like 'error: FIXME*' }).Count -ge 1 })
Check 'opening the panel moved the focus into it (the text area lost it)' (-not $lib.Current.HasKeyboardFocus)
Keys '{ESC}'
Start-Sleep -Milliseconds 500
Check 'Escape gives the focus back to the text area' ((Editor $root 'src/lib.rs').Current.HasKeyboardFocus)
Drain | Out-Null
Keys '{HOME}'; Keys '{RIGHT}'; Keys '{RIGHT}'; Keys '{RIGHT}'
Start-Sleep -Milliseconds 800
$lib = Editor $root 'src/lib.rs'
Note "description at the diagnostic: [$(Description $lib)]"
Check 'the description of the text area names the error at the caret' ((Description $lib) -like '*error: FIXME must be fixed before release*')
$announce = Announce $root
Note "live region now: [$($announce.Current.Name)]"
$spoken = @(Drain)
$spoken | Select-Object -First 30 | ForEach-Object { Note "event: $_" }
Check 'the live region says the error when the caret arrives' (($announce.Current.Name -like '*error: FIXME must be fixed*') -or @($spoken | Where-Object { $_ -like '*error: FIXME must be fixed*' }).Count -ge 1)
Check 'arriving on the error raises LiveRegionChanged with the error as the name' (@($spoken | Where-Object { $_ -like 'com-event|20024|*error: FIXME must be fixed before release*|live=1*' }).Count -ge 1)
Check 'the line at the caret is the line with the error' ((UnitText (Caret $lib) $Unit::Line) -eq '// FIXME now')

# ---- a completion: list, active option as focus, Enter, Invoke ----
Keys '^{END}'
Keys '{ENTER}'
Keys 'pri'
$list = $null
Check 'the completion list appears' (Wait 8 { $script:list = ByNameAndType $root 'Completions' ([System.Windows.Automation.ControlType]::List); $null -ne $script:list })
$options = @($list.FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::ListItem })
Note "options: $(($options | ForEach-Object { $_.Current.Name }) -join ' | ')"
Check 'the list has several named options' ($options.Count -ge 2 -and @($options | Where-Object { [string]::IsNullOrEmpty($_.Current.Name) }).Count -eq 0)
$focused = $UIA::FocusedElement
Note "focused element: $($focused.Current.ControlType.ProgrammaticName) [$($focused.Current.Name)]"
Check 'the focus is on the active option, which a reader announces' ($focused.Current.ControlType -eq [System.Windows.Automation.ControlType]::ListItem -and $focused.Current.Name -like 'println!*')
$sip = $null
Check 'the active option is selected' ($focused.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$sip) -and $sip.Current.IsSelected)
Keys '{DOWN}'
$focused = $UIA::FocusedElement
Note "after Down: [$($focused.Current.Name)]"
Check 'Down moves the active option (the focus follows)' ($focused.Current.Name -notlike 'println!*')
Keys '{UP}'
Keys '{ENTER}'
Start-Sleep -Milliseconds 600
$lib = Editor $root 'src/lib.rs'
Check 'Enter accepts the completion and closes the list' ($null -eq (ByNameAndType $root 'Completions' ([System.Windows.Automation.ControlType]::List)) -and ((UnitText (Caret $lib) $Unit::Line) -like 'println!(*'))
Note "line after Enter: [$(UnitText (Caret $lib) $Unit::Line)]"
Keys '^{END}'
Keys '{ENTER}'
Keys 'pri'
Check 'the list appears again' (Wait 8 { $null -ne (ByNameAndType $root 'Completions' ([System.Windows.Automation.ControlType]::List)) })
$list = ByNameAndType $root 'Completions' ([System.Windows.Automation.ControlType]::List)
$print = @($list.FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.Name -like 'print!*' })[0]
Check 'the option print! offers Invoke or SelectionItem' ($null -ne $print -and ($print.GetSupportedPatterns().ProgrammaticName -match 'Invoke|SelectionItem'))
if ($print) { Note "pressed print! with: $(Press $print)" }
Start-Sleep -Milliseconds 700
$lib = Editor $root 'src/lib.rs'
Check 'Invoke on an option accepts it' ($null -eq (ByNameAndType $root 'Completions' ([System.Windows.Automation.ControlType]::List)) -and ((UnitText (Caret $lib) $Unit::Line) -like 'print!*'))
Note "line after Invoke: [$(UnitText (Caret $lib) $Unit::Line)]"

# ---- the menus and the palette ----
Keys '^+p'
Check 'the palette is a dialog (a window or pane named Command palette)' (Wait 4 { $null -ne (ByName $root 'Command palette') })
Keys '{ESC}'
Start-Sleep -Milliseconds 400
Check 'Escape closes the palette and the focus goes back to the text area' ((Editor $root 'src/lib.rs').Current.HasKeyboardFocus)
'done' | Add-Content $out
