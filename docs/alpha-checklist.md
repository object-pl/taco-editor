# Alpha checklist: two weeks of daily use

Alpha criterion 1: this repository is edited in Taco on Windows and on the tablet for two weeks, without
falling back to another editor for anything Taco claims to do. This file is the checklist for those
two weeks: how to set up each device, what to do every day and what to watch for, how to report a problem,
and where the logs are. It is written for the person who does the two weeks.

The criterion is about falling back. A day counts when every change to this repository was made in Taco and
nothing Taco claims to do was done somewhere else. The moment another editor is opened for a task Taco is
meant to do, that is a finding; write it in the fallback log (below) with the reason, and the two weeks are
counted from the next day that is clean.

## Setup

### Windows desktop and laptop

1. Rust 1.91 or newer, `git` on the `PATH`, and `rust-analyzer` (`rustup component add rust-analyzer`).
2. Build both programs and keep them together: `cargo build --release -p taco-editor -p taco-tray`. The
   editor is `target\release\taco.exe`, the node in the tray `target\release\taco-tray.exe`. A shortcut to
   `taco.exe` with the path of the repository as its argument opens this repository.
3. Settings: `%APPDATA%\Taco` holds `group.toml` and `machine.toml` (the editor), `taco.log` (the editor's log)
   and the folder `node` (the node's keys, `node.log` and its own `machine.toml`). `TACO_CONFIG_DIR` moves
   all of it. The log level is `info`; `TACO_LOG=debug` in the environment of the shortcut raises it.
4. Make the group once, on the desktop: `taco-node init --group-dir %APPDATA%\Taco\node`. It prints the 12-word
   recovery code once, in the terminal; write it down, because only the code removes a device later. The other
   devices join it (see Pairing). A `node` folder of a version before round ten (with `group.key`) does not load, and
   the group is made again.
5. The node: start `taco-tray.exe`, check its icon (tooltip: peers and tasks), open its menu and turn on "Start at
   login". Restart the machine once and check that the icon is there without starting anything.
6. Exclusions: the tray menu entry "Exclusions" opens `machine.toml` of the node's folder. The laptop on battery
   should not build for the others, so it gets

   ```toml
   [[exclude]]
   kind = "build"
   [[exclude]]
   kind = "test"
   ```

   (kinds: `build`, `test`, `format`, `agent`, `lsp`; `project = "taco"` limits an entry to one project).
   Restart the tray after editing. The desktop leaves its list empty.
7. The project: `.taco/settings.toml` in the repository holds `session.remote` (the repository's remote, or a
   private one) and the token variable (`session.token_env`, default `TACO_SESSION_TOKEN`); set the
   variable for the user, not in a file of the repository. The repository must be a git checkout whose `HEAD`
   the remote has.

### Tablet

1. Build and install: `cargo ndk -t arm64-v8a -o apps/taco/android/app/src/main/jniLibs build -p taco-editor
   --release`, then `cd apps/taco/android && gradle assembleDebug` and `adb install -r
   app/build/outputs/apk/debug/app-debug.apk`. The package is `pl.taco.editor`.
2. The workspace folder of the app is `/sdcard/Android/data/pl.taco.editor/files/workspace`. The repository
   comes there as a clone, or with `scripts/android-push.sh <folder> workspace` (it also fixes the permissions;
   a folder that `adb` made is unreadable to the app until they are fixed). The intent extra `folder` opens
   another folder.
3. The tablet runs no builds and no language server of its own. Its node (made by pairing, below) excludes
   every kind of work; `lsp.rust = "node:auto"` in the tablet's settings asks the group for rust-analyzer.
4. A hardware keyboard is part of the daily use: check Ctrl+S, Ctrl+P, Ctrl+Shift+P, the arrow keys, Ctrl+C
   and Ctrl+V in the editor with the soft keyboard hidden and shown.

### Pairing (once per device)

1. On a device of the group: palette, "Device: Pair a device (QR code)", or "Pair a device" in the tray menu. It
   shows a QR code and the code as text (`taco-pair:1:...`, one use, five minutes) with a "Copy code" button and
   listens on the local network.
2. On the new device: "Device: Join a group". On the tablet choose "Scan QR code", allow the camera when Android
   asks, and point it at the QR code; or paste or type the code (long press in the field opens Paste).
3. Check: the tray tooltip of the desktop counts the new peer, and "Session:
   Show state" says what the session is doing.

To remove a device (the weekly check below): on the desktop open the Group panel (Ctrl+Alt+G), select the
tablet's row and press "Remove <name> from group..." (for example "Remove tablet from group..."). The window lists
the devices that leave; type the 12 words of the recovery code into the hidden field and press "Remove 1 device". On
the tablet choose "Leave this group", then pair it as above; it joins under a new key.

## Every day

Write the day's result in the log at the end of the day: clean, or what fell back to another tool. Items
that are not a daily thing say how often.

| Area | Do | Watch for |
|------|----|-----------|
| Editing | Edit this repository in Taco: open files with Ctrl+P and the tree, edit, Ctrl+S, close tabs, find in files with Ctrl+Shift+F, fold with Ctrl+Shift+[ | a keystroke that does nothing or does something else; a lost character; undo that goes too far or not far enough; slowness on large files (note the file and the size); a tab that closes with unsaved changes without asking |
| Files on disk | Change a file outside (git checkout, a formatter, `cargo fmt`) while it is open; create and delete a file; save the same file twice | the open file not reloading; "changed on disk" on a file with no changes of mine; overwriting without the second Ctrl+S; the tree not showing a new file within a second or two |
| Session handover | Close the editor on one device in the evening and open it on the other in the morning; leave unsaved buffers; move the caret and scroll | tabs, carets, scroll or unsaved text different on the other device; more than 10 seconds to open; a read-only device that does not say why; a `fork/` branch appearing without a reason |
| Cut off | Once or twice: turn off Wi-Fi on one device with a session held and edit, turn it on again | the device saying nothing; a `fork/<device>-<date>` branch that is missing or that lost the edits; anything overwritten on the remote |
| Pairing | Once a week: remove the tablet from the group on the desktop with the recovery code and pair it again | an old code that still works; a removed device that still connects |
| Tasks and tests | From the tablet: View, Show tasks, run `cargo test` on the desktop; Ctrl+C in the middle of a long run; "Rerun failed"; the test explorer (Ctrl+Alt+T) for a single test and for a Gherkin scenario | output that stops streaming; Ctrl+C that does not stop the run on the node; a failed test missing from the list or without its source line; the "why here" line naming a machine that should have been excluded |
| Node and exclusions | Check the tray tooltip in the morning; pause the node from its menu and start a task from the other device | a task started on a paused or excluded machine; the node not running after a restart; `node.log` growing without a task |
| Agents | Start an agent on a node for a small task (View, Show agents); answer its permission requests from the tablet; review its branch in the diff view and accept it, and reject one | a request that does not reach the tablet; an approval that does nothing; a change in the diff that differs from the branch; a branch that merges without the second press |
| Language server | Completion, hover (Ctrl+K Ctrl+I), definitions (F12 and back with Alt+Left), references (Shift+F12), problems (F8, Ctrl+Shift+M) on the desktop and, through the node, on the tablet | completion that opens late or not at all; a diagnostic that stays after the fix; "no language server" on the tablet while the node is up |
| Terminal | Ctrl+J on the desktop: `git status`, `cargo check`, a long output, Ctrl+C, resizing the panel | wrong characters or colours; the shell not starting; a prompt that moves when the panel is resized |
| Diff and git | "Source control: Changes (git)" (Ctrl+Shift+G): stage, revert one change, compare with saved | a staged hunk that is not what the diff showed |
| Browser | Twice a week: open the session of a node in Firefox and Chrome (`docs/web.md`), edit a file, save | a different text from the desktop; keys that the browser keeps for itself |
| Screen readers | Once a week with NVDA and with TalkBack on: `docs/accessibility.md`, "Checking criterion 6 by listening" | anything silent, doubled or very long |
| Performance | Typing in a long file, opening the palette, switching tabs | a frame that visibly drops; the fan of the laptop; battery use of the tablet over an evening |

## Fallback log

One line per fallback, kept in a file outside the repository:

```
2026-12-03  Windows  opened the file in <other editor>  because: <what Taco could not do>  issue: <number>
```

An entry without an issue number is not finished.

## Reporting a problem

One issue per problem, with these fields: the device and the build (the commit of the checkout it was built from,
`git rev-parse --short HEAD`), what was done (the keys, in order), what
happened, what was expected, and whether it can be repeated. Attach the lines of the log around the time and a
screenshot. A problem that loses work (a file, a buffer, an edit, a session) is marked `data loss` and is stopped
on: the two weeks do not go on with that device until the cause is known.

Where the logs are:

| What | Where |
|------|-------|
| The editor on Windows | `%APPDATA%\Taco\taco.log` (rotates to `taco.log.1` at 2 MB; panics are in it). The file is written by the program itself; `TACO_LOG=debug` for more |
| The node in the tray | `%APPDATA%\Taco\node\node.log`, opened by the tray menu entry "Open log" (rotates at 2 MB) |
| The editor on the tablet | `adb logcat -d \| grep -i taco` (the level is info), or `adb logcat -d -s RustStdoutStderr` for panics |
| The node of the tablet | `adb shell run-as pl.taco.editor cat files/node/node.log` (debug build) |
| The status line | the "status" messages of the editor, in order: the endpoint has them (`taco_status`) and the status line in the top bar shows them; session lines are prefixed `Session:` |
| A headless node on Linux | `journalctl --user -u taco-node`, or `node.log` of its group folder |
| Windows crash dialogs | Event Viewer, Windows Logs, Application, source "Application Error", program `taco.exe` |

For a problem that can be repeated on a machine with a debug build, the automation endpoint helps: `docs/testing.md`
says how to start the editor with it and how an agent or a script reads the tree and takes a screenshot.

## When the two weeks end

The criterion holds when 14 clean days in a row are logged and no `data loss` issue is open. The log of the
days and the closed issues are what the alpha review reads.
