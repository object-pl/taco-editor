# Accessibility

Alpha criterion 6: NVDA on Windows and TalkBack on the tablet can open a file, move through it, read
diagnostics and accept a completion. This file says what the editor exposes, what is checked by machine
and where the evidence is, how to check the criterion by listening (NVDA and TalkBack, step by step), and
what is known not to work. The rules behind it are in `docs/spec.md`, section 5.1.

## What is exposed

Every widget describes itself with an `Access` (`src/a11y.rs` of object-kit-apps). `Ui::accessibility_update`
turns the laid out UI into an AccessKit `TreeUpdate`; `taco-platform-winit` hands it to AccessKit's Windows
adapter (UI Automation) or Android adapter (`AccessibilityNodeInfo`), `taco-platform-web` to the ARIA mirror.
A widget with an action and no node fails `Ui::audit_accessibility`, and `A11yTree::audit` fails a control
without a name, a toggle without a state, a dialog that is not modal, a tab without a selected state and a
list item without a position. The test `every_surface_has_names_states_and_a_consistent_tree` runs both on
the shell, a file, the palette, search, every panel, every menu and both themes.

| Surface | What a screen reader gets |
|---------|---------------------------|
| Text area | Role multi-line text input, named by the path of the file. Its text is a text run per line of the document (the visible lines, eight lines of margin and the caret's line, at most 300 lines; on Android the caret's line and three on each side), each run with the line break at its end (on Windows with an invisible char before the break of a line that has text), the length of every character, the start of every word and its place on the screen. A line longer than 255 characters is several runs, cut at word starts and linked as one visual line. The caret and the selection are a text selection over the runs. The gutter is not text, so line numbers are never read. The description says "Line 2 of 4, column 23." and, when there is one, the diagnostic under the caret and "N characters selected." A device that lost its session is read-only. |
| Text area, from the reader | `SetTextSelection` moves the caret or the selection (this is how a reader moves its cursor and how TalkBack reads by character, word and line). `Click` on the text area focuses it. |
| Single-line field | Role text input with label, placeholder, value and one run; `SetTextSelection` works too. |
| Completion list | A list box named "Completions" with an option per entry (label, kind or detail, position "2 of 7", selected). The text area names the active option and says it is expanded, so the platform reports the active option as the focus: NVDA says "println!, macro, 1 of 6" and TalkBack reads the option. Up, Down, Enter and Tab work as before; the click action on an option accepts it (a double tap in TalkBack, Invoke in UI Automation). |
| Diagnostics | Underlined in the text. At the caret: in the description of the text area and, when the caret arrives on one by moving (not by typing), in the live region of the status bar ("error: FIXME must be fixed before release"). F8 and Shift+F8 say "Problem 1 of 3, error: ..." The Problems panel lists them as list items. |
| Status | There is no status bar; the status line is at the right end of the top bar. One group named "Status" with the caret position, the language and the unsaved count (the editor shows them in the right end of its tab strip); it is not a live region, so moving the caret says nothing. Inside it a polite live region whose name is the message: the session state, agent requests and the last message of the editor ("Saved src/main.rs", "Test explorer: 12 tests ..."). |
| Tasks and tests | Status lines "Task status" and "Test summary" are polite live regions; the test tree, the output and the details are named groups. |
| Agents | The panel is a region with named buttons and a prompt field. A permission request is a group "Approval request: ... asks ..." with the buttons Allow once and Reject, and a line in the live region of the status bar. The activity log is a status that is not live, so a working agent does not talk. |
| Dialogs | The command palette and the menus are dialogs, named and modal. The focus moves into them when they open and back to where it was when they close. |
| Panels | Opening a panel from a command (Problems, Tasks, Tests, Agents, References, Changes) puts the focus in its body; Escape in a panel, or closing it, gives the focus back to the open file. Escape in the terminal goes to the program in it. |
| Regions | F6 and Shift+F6 move the focus between the side panel, the editor and the bottom panel. Every region is a named landmark. |
| Tabs, tree, lists, menus | Tab list "Open files" with tabs that say whether they are selected and a Close button each; a tree with levels, expanded state and positions; list boxes with positions; menus with shortcuts. |
| Focus | The focused element shows a one pixel ring in the focus colour after a key; after a press of the pointer only text fields and the current row of a tree or a list show it (`docs/look.md`, "Focus"). The text area and the terminal show their caret instead. |
| Contrast and motion | "Theme: Toggle high contrast" (Ctrl+Alt+H) switches to the matching high contrast theme, Contrast Night for a dark theme and Contrast Day for a light one (7:1 for text, tested for every theme; `docs/look.md`), "Theme: Choose theme" lists the eight themes, "Theme: Toggle reduced motion" (Ctrl+Alt+M) stops the caret blink and the fades. |
| Text size | On Windows the window follows the display scaling (DPI) of the monitor. On Android the editor follows the density of the screen; the font size of the system settings is not followed yet (see the gaps). |

Two rules came out of the checks on Windows and explain choices that look odd in the tree:

- UI Automation raises its live region event when the name of the region changes, not when its value
  does. A live region therefore carries its text in its name (`Access::live` with a value makes the name
  "label: value", the status bar has the message as its name and no name while it is empty).
- AccessKit's Android adapter reads the text of a node from its runs and puts the label in the content
  description, so a text area has no value of its own; its value would be taken as the whole text and the
  selection would point into the wrong string.
- The line break is a char of its line (AccessKit marks the end of a paragraph by a run that ends with `
`),
  and the char after the caret at the end of a line is the one a reader says. On Windows an invisible
  char (U+200B, zero width space) therefore stands before the line break of each line that has text
  (`taco_ui::ReaderProfile::WINDOWS`, set by the host). NVDA passes it to the synthesizer as it is and
  says nothing for it, where it said "line feed" for the break; an empty line keeps the plain break and
  NVDA still says "blank". The offsets of the runs differ from the document's by one after the end of
  the text of a line (`TextLines::locate`, `offset`).
- TalkBack reads the whole text of an edit box when the focus lands on it, and AccessKit's Android
  adapter makes that text from the runs. On Android the text area therefore exposes the caret line and
  three lines on each side (`ReaderProfile::ANDROID`), 7 lines at most, in place of the visible lines
  and a margin of eight. Reading by line, word and character works inside the window; the caret keys and
  the reader's moves slide the window.

## What is checked by machine

| Check | Where | What it proves |
|-------|-------|----------------|
| Tree tests | `crates/taco-app/tests/screen_reader.rs` (12 tests), `crates/taco-ui` | runs per line, caret and selection across runs, word starts, long lines, `SetTextSelection`, the reader's walk, live regions, diagnostics, completion, names and states on every surface, F6, Escape, focus return, the mirror |
| The reader's moves | `crates/taco-automation/src/reader.rs` | the code of `accesskit_android::Adapter::traverse_text` for characters, words and lines on the tree of the application, ending in the `SetTextSelection` request both adapters send; used by the scenarios on every platform |
| Gherkin | `tests/features/screen_readers.feature`, steps in `tests/acceptance/src/reader_steps.rs` | the four actions as scenarios, headless, loopback, on the Windows VM and on the tablet through the endpoint (60 scenarios, 548 steps headless and loopback) |
| UI Automation | `scripts/windows-vm-a11y.sh`, `scripts/windows-vm/uia-a11y.ps1` | what NVDA and Narrator read: Text pattern (text, selection, move by line, word and character, Select, bounding rectangles), names and control types, the focus on the active completion option, Invoke, the live region event (`LiveRegionChanged`, caught with the COM client), focus return |
| NVDA itself | `scripts/windows-vm-a11y.sh --nvda`, `scripts/windows-vm/nvda-a11y.ps1` | a portable NVDA with the silent synthesizer and its log at the input/output level: the text it said for the keys of the four actions |
| Android | `scripts/a11y-android.sh`, `tests/acceptance/examples/a11y_android.rs`, `scripts/acceptance-android.sh` | `uiautomator dump` after each stage: EditText with the whole text, content description, focus, the live region, the completion options; the scenarios on the tablet |
| Browser | `taco-aria-snapshot` (`tests/web-driver`), `taco_platform_web::aria::html_of` | the mirror pages of the flow read with the accessibility tree of Chromium (`Accessibility.getFullAXTree`: names, roles, states, text per line); in Firefox, which has no call for its tree, the roles and names are read from the DOM of the mirror |

Results of the run of 2026-12-02 (the Linux laptop, Windows VM, Galaxy Tab A9+ with Android 16, after the line break and
the window of the text area were changed) are in `docs/a11y-check/`; the run of 2026-12-01 is in the history of git:

- `windows-uia.txt`: 52 checks of the UI Automation run, all true (the new one: the char after the caret at the end
  of a line is the invisible char, not the break).
- `windows-nvda-speech.txt` and `-raw.txt`: what NVDA 2026.3.1 said for the keys of the four actions (the log of the run).
  The End key said "line feed" on 2026-12-01 and says the invisible char (`200b`) now; a CRLF file said "carriage return".
- `tablet-uiautomator.txt` and `tablet/`: the 15 checks and the dumps of the six stages on the tablet (the sixth: a long
  file, the text area exposes four lines with the caret on the first).
- `browser-aria-snapshot-chromium.txt` and `-firefox.txt`: the snapshots of the mirror.

### Commands

```
cargo test -p taco-app --test screen_reader                  # the tree tests
cargo test -p taco-acceptance --test acceptance              # all features, headless
TACO_DRIVER=loopback cargo test -p taco-acceptance --test acceptance
scripts/windows-vm-a11y.sh [--no-build] [--nvda]            # the Linux laptop: UI Automation, optionally NVDA
scripts/acceptance-windows-vm.sh                            # the features on the VM through the endpoint
scripts/a11y-android.sh                                      # the Linux laptop: the tablet, uiautomator
scripts/acceptance-android.sh                                # the features on the tablet
TACO_ARIA_HTML_DIR=out cargo test -p taco-app --test screen_reader && cargo run -p taco-web-driver --bin taco-aria-snapshot -- out [--browser chromium|firefox]
```

### NVDA in the VM

NVDA is GPL. It is a test tool here, run from a portable copy inside the test VM and never part of Taco or
linked into it. The copy is made once, silently, from the installer of NV Access (signed by NV Access
Limited; the script checks nothing else, so check the signature when downloading):

```
Invoke-WebRequest https://download.nvaccess.org/releases/stable/nvda_2026.3.1.exe -OutFile C:\taco\nvda-dl\nvda_2026.3.1.exe
C:\taco\nvda-dl\nvda_2026.3.1.exe --create-portable-silent --portable-path=C:\taco\nvda-portable
```

`nvda-a11y.ps1` starts it with `--minimal --disable-addons --log-level=12`, its own configuration folder and
`synth = silence`, so the VM needs no audio device, and reads what it said from the log: the lines `Speaking [...]`
of the module `speech.speech.speak`. A synthesizer that is silent still receives everything NVDA would say.

## Checking criterion 6 by listening

The machine checks stand in for the platform layer; they do not stand in for ears. The check by a person is
the last scenario of `screen_readers.feature` (`@manual`). Two things are worth the listening more than the
rest: whether the speech is short enough to follow, and whether anything is spoken twice or not at all.

### Windows, NVDA

Preparation.

1. A Rust project with a `Cargo.toml` and `rust-analyzer` installed (`rustup component add rust-analyzer`).
   Put a deliberate error in `src/main.rs`, for example `let x: u32 = "text";` inside `main`, and save.
2. Start NVDA (Ctrl+Alt+N or the shortcut). Speech viewer on: NVDA menu (NVDA+N), Tools, Speech viewer. It
   shows every phrase and is easier to read than to remember.
3. Start `taco.exe C:\path\to\project` from a shell or the shortcut. NVDA says "Taco, window".
   If the log is wanted: `%APPDATA%\Taco\taco.log`.

Open a file.

4. Ctrl+P. Expected: "Go to file, dialog", then "Go to file, edit, Type a file name, blank".
5. Type `main`, press Enter. Expected: the file opens; NVDA says the name of the file, "edit", "Line 1 of N,
   column 1." and the first line of the file. A short message from the status bar can come first
   ("Opened src/main.rs").

Move through it.

6. Down and Up: NVDA reads the line each time, including its indent. It says "blank" for an empty line.
7. Left and Right: the character. At the end of a line NVDA says nothing (the char it reads there is the
   invisible one, see "What is exposed"); it said "line feed" before 2026-12-02. If it says "line feed",
   "carriage return" or "space", report it with the version of NVDA and the synthesizer.
8. Ctrl+Right and Ctrl+Left: a word, with the indent as one stop and the symbols of `println!("` as another.
9. Shift+Right and Shift+Down: NVDA says the text and "selected".
10. NVDA+Up arrow (the desktop layout) reads the current line, NVDA+Down (say all) reads on from the caret.
    NVDA's review cursor (NVDA+numpad 7, 8 and 9 for the desktop layout) moves through the text without
    moving the caret and reads what a text range gives it.

Read a diagnostic.

11. Go to the line with the error by arrow keys. Expected: after the line, a second phrase, "error: ..." with the
    message of rust-analyzer (it can take a few seconds after opening the file for the first diagnostics).
12. F8 goes to the next problem and says "Problem 1 of 1, error: ...". Ctrl+Shift+M opens the Problems
    panel and the focus is in its list: NVDA says "Problems, grouping", "Problems, list", then the first entry.
    Escape returns to the text.
13. NVDA+Tab (read the focus) on the text area repeats the name, the position and the diagnostic.

Accept a completion.

14. On an empty line type `pri`. Expected: the list opens and NVDA says "Completions, list", then the first
    option with its place: "println!, macro, 1 of 6". Down says the next option, Up the one before.
15. Enter or Tab accepts. NVDA reads the line with the inserted text; with a snippet it says the placeholder
    as selected ("text, selected"). Typing replaces it.
16. Escape instead of Enter closes the list and says nothing about it.

Other things that should be heard once.

17. F6 three times: "Explorer, grouping", "Project files, tree view" (the side panel), then the editor, then the bottom
    panel when it is open. Shift+F6 goes back.
18. Ctrl+Shift+P: "Command palette, dialog", "Command palette, edit, Type a command". Escape: the text area again.
19. Ctrl+S: a short "Saved src/main.rs". Moving the caret says nothing but the text.

What a failure looks like: silence after a key that should be read; the whole file read when the text area
gets the focus; the same phrase twice; "Announcements" or a position ("Ln 4, Col 9") spoken while only the
caret moved.

### Android, TalkBack

Preparation.

1. Install the build (`adb install -r app-debug.apk`; see the README) and open the project folder it starts on.
   The hardware keyboard is useful for typing and for the editor's own keys; TalkBack is used by touch.
2. Settings, Accessibility, TalkBack: on. Samsung's TalkBack asks for a short tutorial the first time. The
   volume key shortcut (both keys for three seconds) is quicker once it is set.
3. Gestures with TalkBack on: one finger touches or drags to explore, a swipe right or left moves to the next or
   previous item, a double tap activates the item with the focus, a two-finger swipe scrolls.

Open a file.

4. Swipe to the explorer, to `src`, double tap. Swipe to `main.rs`, double tap. Expected: TalkBack says the
   name, "main.rs"; after the double tap the file opens and the focus can be moved to the text area, which TalkBack
   announces as "src/main.rs, edit box" followed by the text it holds.
5. The text area exposes the caret line and three lines on each side, so TalkBack reads up to seven lines when
   it lands on it. If it reads more, or if seven lines are too many to listen to, that is the thing to
   report (see the gaps).

Move through it.

6. Set the reading control to Lines (TalkBack menu, Reading controls; or the gesture the device is set to; on
   Samsung: Settings, Accessibility, TalkBack, Settings, Customization menu or the Reading controls gesture). Swipe up or down moves
   by line: TalkBack reads the line and the cursor of the editor follows. Set it to Words, then Characters, and
   repeat.
7. With the hardware keyboard: arrow keys move the caret as on Windows; TalkBack says the character or the line
   it moved to.

Read a diagnostic.

8. With rust-analyzer on a node (`lsp.rust = "node:auto"`), or the scripted server in a test build, put the
   caret on the error line. TalkBack announces the status message "error: ..." as a live region, after the line.
9. F8 on the keyboard says "Problem 1 of 1, error: ...". The Problems panel entries are list items; double tap
   opens one.

Accept a completion.

10. Type `pri` (soft keyboard or hardware keyboard). TalkBack says "Completions" and focuses the first option; swipe right or
    left moves through the options, each read as "println!, macro".
11. Double tap on an option accepts it and closes the list. Enter on the keyboard accepts the selected one.

Return TalkBack to the state it had: Settings, Accessibility, TalkBack, off. The machine checks never switch
it on.

## Known gaps

- The phone layout has not been run with TalkBack. The swipe between panels is a gesture that TalkBack's own swipes (explore by touch) replace; the panel button and its list are the way a TalkBack user changes panel, and they have roles and labels (`Panel: Explorer`, a menu of check boxes).
- Windows: AccessKit's adapter does not implement `GetVisibleRanges` (it returns nothing). NVDA reads the caret
  without it; a magnifier that follows the text may not.
- A Narrator or JAWS user hears the invisible char at the end of a line as the synthesizer treats U+200B;
  NVDA with the silent synthesizer and its log is the only reader checked. A character stepped through by
  the reader's own review cursor (not by the caret keys) takes two steps at the end of a line: the invisible
  char, then the break.
- A multi-line text area has no UI Automation Value pattern (its text is in the Text pattern). Narrator and the
  Windows speech access read the Text pattern; a client that reads only the Value pattern gets nothing.
- The exposed text is a window of the document. A line that is far above or below the caret and not on the
  screen is not in the tree until it is scrolled to. TalkBack's "read from top" reads the window, not the file.
- On Android, the adapter takes the text of the text area from its runs (the whole exposed window) and puts the name
  in the content description, and AccessKit's adapter has no field for a short announcement (file name, line,
  column) apart from that text. The window is therefore the lever: the caret line and three on each side
  (`ReaderProfile::ANDROID`, `caret_window`). The position is not spoken on focus; TalkBack reads the lines
  and the caret keys and moves say where the caret is. Whether seven lines are right is part of the listening
  check. A touch that explores to a line outside the window finds the text area, not that line.
- Browser: the mirror has the lines as text inside an element with the role `textbox`, whose children browsers
  treat as presentational; the caret and the selection are not copied into the DOM selection. A screen reader in
  a browser reads the name, the description and the lines when the textbox is read as a whole, and does not follow
  the caret. The criterion names NVDA on Windows and TalkBack, not the browser.
- Text size: the font scale of Android's settings is not followed. Windows follows the display scaling.
- The agent activity log is not a live region, on purpose; a working agent would talk without end. The
  requests that need an answer are announced.
- Politeness is polite everywhere. The spec asks for configurable detail; there is no setting yet.
- TalkBack was not switched on in the machine checks (the checks must not change the tablet's settings), so the
  speech of TalkBack is not recorded. `uiautomator` shows the node info TalkBack reads, not its words, and not the
  action list: the flag `clickable` is false on AccessKit nodes because the adapter adds `ACTION_CLICK` and does not
  set the flag; TalkBack treats a node with the action as clickable.
