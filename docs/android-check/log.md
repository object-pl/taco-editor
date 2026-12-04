# Android check, 2026-12-04

Galaxy Tab A9+ (SM-X210, Android 16, 1200 x 1920, Gboard), a debug build of the branch `claude/android-parity`
with the `automation` feature, installed with `TACO_VERSION_CODE=1001` after `adb uninstall pl.taco.editor`
(the preview build of 3 December was release signed; the debug key cannot replace it). The group was made on
LAPTOP-MZ1 with `crates/taco-pair/examples/pair_probe.rs`; its node ran there as `taco-node run`. Fake names and
a fake crate only. Screenshots are the PNG files in this folder, taken with `adb exec-out screencap`.

| Feature | Result | Evidence |
| --- | --- | --- |
| Start-up, landscape | works | `01-start-landscape.png` |
| Open folder | fixed: there was no way to open one. The editor lists folders itself | `03-folder-browser.png` |
| Recent folders (File > Open recent, submenu by touch) | works once the commands are offered | log below |
| File tree, tabs, syntax colours | works | `10-editing-soft-keyboard-autosave.png` |
| Editing with the soft keyboard | works; Gboard turned the adb-typed word "typed" into "Type-C" (its own correction of key events sent in a burst) | `10-editing-soft-keyboard-autosave.png` |
| Auto save | works: the file on the tablet held the text 4 s after typing | log below |
| Dock: maximize by double tap on a header | works | `12-panel-maximized-double-tap.png` |
| Dock: drag a splitter or a panel header by finger | a drag scrolled in object-kit-apps 0.2.0; `Element::touch_drag` of object-kit-apps 0.3.1 moves it (the screenshots were taken with the same change as a patch) | `11-splitter-dragged-by-touch.png`, `13-panel-dragged-to-new-place.png` |
| Several Editor panels (View > Editor > Split right) | works | `15-editor-split-right.png` |
| Portrait | works; Split right keeps two columns while the work area is 720 px or wider (the rule of the desktop) | `16-portrait.png` |
| View menu and its submenus by touch | works | `14-view-menu-editor-submenu.png` |
| Themes (View > Theme > Choose theme) | works | `18-theme-ember.png` |
| Group panel | works | `06-group-panel-no-group.png`, `08-group-paired-two-online.png` |
| Join a group (code typed in the box) | works; the node started within a second, no restart (fixed: it needed one) | `08-group-paired-two-online.png` |
| Empty Terminal panel | fixed: it said "No terminal is running"; it offers the shell on another device now | `05-terminal-offers-remote-shell.png` |
| Remote shell from the tablet to the laptop's node | works, typing through Gboard | `09-remote-shell-on-laptop.png` |
| Tasks on a node (`scripts/device-tasks-check.sh`) | works: `cargo test` ran on the laptop, output streamed, "why here" lists the tablet as excluded, the failed test is listed with `failed at src/lib.rs:16`, Ctrl+C stopped the long test after 0.4 s | `tasks/` |
| Language server | the node answers; the demo has no session snapshot, so it says the node has no worktree | status bar |
| Pairing without `peers.txt` | still needs an address of the other node (a line in `peers.txt`, a session remote or a relay); same on the desktop; since the pairing introductions (`peers.known`, hello between nodes) pairing hands over the introducer's address and its peers | log below |
| Accessibility basics | the screen reader scenarios and the accessibility audit pass in the acceptance run; TalkBack by ear not done (low priority) | `acceptance-log.txt` |
| Acceptance suite through the automation endpoint (`scripts/acceptance-android.sh`) | 374 steps pass in 36 of 39 scenarios; the 3 that fail are the `@agents-device` ones, which need a real agent on a node (`scripts/agents-devices.sh`) and are not part of a plain run | `acceptance-log.txt` |
| Tray, window buttons, title bar, rounded outer corners | not applicable on Android | |

## Log

```
tablet: pair_probe code typed in "Join a group" -> "Joined the group; it has 2 devices now"
tablet: Group panel "1 of 2 online" (the laptop's address unknown), after one line in node/peers.txt: "2 of 2 online"
tablet: Terminal on laptop-test started (/bin/bash on laptop-test); echo hello from $HOSTNAME printed the laptop's name
tablet: lib.rs typed into, 4 s later the file on /sdcard/Android/data/pl.taco.editor/files/demo/src/lib.rs held the text
tablet: swipe on the editor/terminal splitter -> the editor scrolled (kit 0.2.0); with the patch the panels resized
tablet: double tap on the Terminal header -> "Terminal maximized"; again -> "Terminal restored"
```

## Found on the way

- Android build in CI: two warnings (`unused_mut`, a never-read field) that `-D warnings` fails on; fixed in the
  pull request that added the Taco APK to CI.
- A debug APK cannot replace a release-signed one; the README says so.
- The device scripts relied on the app opening the folder `workspace`; the app opens the folder opened last now,
  so the scripts pass `--es folder` (a folder equal to the workspace is not opened twice).
- The acceptance run stopped at the second Find-in-files scenario: a search left on shows its results in place of the
  tree, and the remote driver's reset looked for the tree first. It ends the search now.
- The Test explorer needs height: next to the Tasks panel on the tablet it had room for two rows of the tree, so
  `device_tasks` maximizes it first.
