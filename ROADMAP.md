# Roadmap to alpha

This plan takes Taco from the crate skeleton and the first spike to an alpha: the whole
application from stage 1 of the spec (`taco-spec.md`, section 15), used every day by its
owner on his own machines. Phases are ordered by dependency and each ends with a check
that is run before the phases after it start. Sizes: S is up to a week of one person's
work, M two to four weeks, L more than a month. With one person the whole plan is about
nine to twelve months; section "Order and parallel work" shows where a second person
shortens it.

State on 2026-11-30: the workspace has 14 crates with the traits the spec names; the text
area spike runs on Windows (Vulkan) and on a Galaxy Tab A9+ (Android 16, Vulkan on Adreno
619) with touch, scrolling and the Samsung soft keyboard (typing, Enter, Backspace,
suggestions, accents). Atomic conditional pushes to `refs/taco/` work on GitHub and on
Forgejo 16.

## What alpha means

Alpha is reached when all of these hold on the owner's machines (a Windows desktop, a
Windows laptop, the Android tablet, a Linux server):

1. This repository is edited in Taco on Windows and on the tablet for two weeks, without
   falling back to another editor for anything Taco claims to do.
2. A session closed on the desktop opens on the tablet in the same state (files including
   unsaved buffers, tabs, cursors, scroll) within 10 seconds on the home network.
3. From the tablet, `cargo test` runs on the desktop or the Linux server, with the output
   streamed back, Ctrl+C working and failed tests listed.
4. A coding agent (Claude Code over ACP) works on its own branch on a node while every
   editor window is closed; its permission requests arrive on the tablet and its changes
   are reviewed and accepted in the diff view.
5. A session opens in Firefox and Chrome through the relay, with editing and LSP from a
   node.
6. NVDA on Windows and TalkBack on the tablet can open a file, move through it, read
   diagnostics and accept a completion.
7. No data is lost in the cases the spec lists: a device cut off mid-session ends on a
   `fork/` branch, never with overwritten work.

Out of alpha, as in the spec: the team (stage 2), macOS with a UI (Linux: see "Linux desktop"), iOS, undo
history in the session, builds on Android, A2A, remote debugging.

## Decisions

| # | Question | Proposal | Phase |
|---|---|---|---|
| D1 | Text shaping and layout: cosmic-text or parley | parley: it is what the Linebender UI stack builds on, and Rustaco's text grid needs only shaping and fallback from it. Decide with a one-week comparison on the tablet (memory, CJK and emoji fallback, IME preedit). | 2 |
| D2 | Git for sessions: gix or the git command line | Settled by the spike in `docs/push-spike.md`: two adapters behind the `SessionStore` port. `HttpStore` builds the pack and speaks receive-pack over smart HTTP itself (gix 0.91 has no push); it needs no git binary and ran on the tablet. `GitCliStore` runs `git push --atomic --force-with-lease` on desktop machines. gix stays for reading and fetching. Revisit when gix implements push. | 6 |
| D3 | The node on Windows: a service or a tray process | A tray process started at login in alpha; a Windows service after alpha. Built 2026-12-01 (`apps/taco-tray`): see phase 7. | 7 |
| D4 | Agents: which ones in alpha | Taco is a generic ACP client that bundles no agent. The agent is chosen per machine in `[agents]` of `machine.toml`, and its licence is the user's matter (`docs/agents.md` has the entries). The alpha checked two agents: Claude Code through `claude-agent-acp`, and Kilo CLI (MIT) on a local OpenAI-compatible model. Kilo was replaced by taco-agent on 2026-12-03 (D7); the installer and the feed carry no Node.js. Kilo and Claude Code remain as manual instructions in `docs/agents.md` (installed by the user with npm). Codex and Gemini CLI are configured the same way and are not checked. | 8 |
| D5 | The browser in alpha | Yes, as a client of a node session only (spec 6.4), so it needs no git and no local execution. | 9 |
| D6 | Extensions: a plugin API or modules | Modules: an extension is a module with the same contract as the built-in ones, and the editor and its UI are modules too. Outside modules are `.taco` files (a zip with `module.toml`, a signature, and `grammar.wasm` with queries for a language or a WebAssembly component for code). Decided with the owner on 2026-12-02. | 11 |
| D7 | Taco's own coding agent | A separate binary, `taco-agent`, written in Rust (`crates/taco-agent`), decided with the owner on 2026-12-03. It speaks ACP version 1 on stdio, so it is one more `[agents.kinds.NAME]` in `machine.toml` and runs on a node next to the project, in the worktree the node makes. It talks to a model directly: any OpenAI-compatible server with tool calling (`POST /v1/chat/completions`: the company's vLLM, Ollama, LM Studio) or the Anthropic Messages API (`provider = anthropic`, default model `claude-sonnet-5-5`). It has no Node.js and no third-party agent code; its only dependencies besides Taco's own crates are an HTTP client (`ureq`) and ripgrep's search libraries (`grep-regex`, `grep-searcher`, `ignore`). Edits and commands go through ACP permission requests, so the project's `[agents]` policy, the approvals inbox and the diff review apply to it as to any agent. It replaced Kilo CLI as the local-model agent after it passed the same scenarios on the tablet and in the Windows VM. Kilo was replaced by taco-agent on 2026-12-03; the installer and the feed carry no Node.js. | 12 |

## Phase 0: engineering base (S)

- The public repository https://github.com/object-pl/taco-editor (MIT), with branch
  protection on `main`.
- CI on GitHub Actions: `cargo fmt --check`, `cargo clippy -D warnings`, tests,
  `cargo deny check`, an Android build (`cargo ndk` and Gradle, the setup of the Linux laptop),
  and a web build once phase 3 adds it.
- The review checklist from the spec as a file: every widget emits an accessibility node,
  a trait has two implementations or a planned second one, no singletons, no code from
  Zed's GPL crates.
- `taco-spec.md` moves into the repository (`docs/spec.md`), so plan and design change in
  the same reviews.

Done 2026-11-30: CI (`.github/workflows/ci.yml`: Linux and Windows tests, clippy, fmt,
cargo deny, the Android APK), the spec in `docs/spec.md`, the checklist in `docs/review.md`,
and `main` protected by those four checks.

Check: a pull request with a clippy warning or a GPL dependency fails CI.

## Phase 1: Rustaco changes for Taco (M)

Work in the Rustaco repository, all additions within 1.x (no breaking change):

- A public painter in `rustaco-view`: a `Painter` trait (rectangles, glyph runs with a
  style id, clipping) and one function that paints a `Frame` into it with the theme's
  colours. `rustaco-web` and `rustaco-desktop` move onto it.
- The input logic of `rustaco-desktop` (keymap context, page and vertical moves, IME
  preedit and commit, click counting, drag selection, reveal after an edit) as a published
  crate that takes normalized input events, with the event type defined there.
- Theme colours and the style table without the `engine` feature.
- Touch: selection handles, scrolling with inertia, and an API for a row of programmer keys
  above the soft keyboard. ROADMAP decision D4 of Rustaco (touch out of scope) is reversed.
- Accessibility data for the text area: current line, selection, nearby context,
  diagnostics under the caret, as plain data the UI turns into AccessKit nodes.
- The IME buffer model the spike needed on Android: a way to tell the platform where the
  caret is and what text surrounds it, so the soft keyboard and the editor stay in step.

Check: the spike runs on Windows and the tablet with no code copied from `rustaco-desktop`
and draws through the public painter; Rustaco's own browser and desktop tests still pass.

## Phase 2: taco-ui (L)

- `taco-render`: a wgpu scene with primitives grouped into batches, a glyph atlas, clipping
  and layers; one backend per GPU API through wgpu (DX12 and Vulkan on Windows, Vulkan and
  GLES on Android, WebGL2 in the browser).
- Text through the D1 choice: shaping, fallback fonts, emoji.
- Layout with taffy; the state model of entities and contexts; actions and keymaps resolved
  along the focus path (ideas from GPUI, Apache-2.0, read and not copied wholesale).
- Widgets: panels and splits, tabs, a virtualized list, a tree, an input field, popups
  anchored to text, a terminal grid, the Rustaco text area.
- AccessKit: every widget builds its node; a test helper asserts on the accessibility tree.
- High contrast (Rustaco's 7:1 theme) and reduced motion.

Status 2026-11-30: done except the terminal grid, the diff view, NVDA and TalkBack checks, AccessKit adapters (phase 3) and real window insets (phase 3). The gallery runs on Windows and on the Galaxy Tab A9+; 16 tests assert on its accessibility tree.

Check: a gallery app shows every widget on Windows; CI asserts on its accessibility tree;
NVDA reads the tree, a list and the text area.

## Phase 3: platforms (L)

- `taco-platform`: the full trait from the spec: windows, input, IME, clipboard,
  accessibility, file watcher, PTY.
- Windows: winit, AccessKit's UI Automation adapter, the clipboard, ConPTY, a file watcher.
- Android: GameActivity with the IME model from phase 1 (caret and surrounding text in
  sync), window insets (the spike draws under the status bar), lifecycle (`onPause` asks
  the session for a snapshot), TalkBack through AccessKit's Android adapter, the hardware
  keyboard, and the system fonts from `/system/fonts`.
- Web: wgpu on WebGL2, the hidden input element and the ARIA mirror of the accessibility
  tree (AccessKit has no web adapter), clipboard events.

Status 2026-11-30: done for Windows and Android, skeleton for the web. `taco-platform` has the ports (platform services, window, app, events, IME client) and a headless implementation; `taco-platform-winit` is the host both native platforms share. Windows: UI Automation through AccessKit (a VM script reads the tree and presses a button through the Invoke pattern), clipboard, ConPTY, `notify`. Android: real insets and keyboard height through JNI, the soft keyboard model (Backspace works after a touch moved the caret), the hardware keyboard, `Paused` on focus loss (winit 0.30 swallows `onPause`), the accessibility tree through AccessKit's Android adapter (read back with `uiautomator dump`), clipboard through JNI. Not done: a TalkBack session by ear, `onPause` itself (needs a Java hook), the whole web host (see the crate docs of `taco-platform-web`). PTY resize is done (`Pty::resize`, `PtySpec` carries the size).
Check: the gallery app from phase 2 runs on all three; on the tablet the soft keyboard
edits after the caret was moved by touch, and TalkBack reads a list.

## Phase 4: the editor on one device (L)

- `taco-app` as a mediator: workspaces, panels, the file tree, tabs, the command palette,
  find in files, settings in layers (group, machine, project).
- Rustaco with syntax highlighting (tree-sitter builds with the NDK), folding, completion,
  diagnostics, the diff view (accessible as a list of changes).
- LSP through `rustaco-lsp` on the same device, so a language server can later move to a
  node behind the same API.
- A terminal panel on the local PTY.
- Memory: an inactive workspace keeps only its status stream (spec 5).

Check: a week of editing this repository on Windows in Taco alone; on the tablet, browsing
and editing it with LSP from a local rust-analyzer is not required (it runs on a node in
phase 7).

Status 2026-11-30 (branch `night/app`): done on one device, not yet a week of daily use.
`taco-app` is the mediator (workspaces, file tree, tabs, command palette with commands, go to
file and workspace switching, find in files, settings in three TOML layers, 24 commands on keys,
menus), `apps/taco` is its winit host (Windows, Linux, Android), `taco-term` is the terminal model
(vte) and the terminal panel runs on the local PTY of `taco-exec`. Syntax highlighting and
folding come from `rustaco-syntax` (tree-sitter; Rust, TOML, JSON, Markdown, YAML, Bash, Python,
JavaScript, HTML, CSS compiled in, the C code builds for aarch64-linux-android). The language
server client (`rustaco-lsp`) starts rust-analyzer on this device, opens buffers on it, sends
edits and shows its diagnostics in the problems panel; tested against a scripted server.
The memory rule holds: an inactive workspace keeps its status stream and nothing else (tested by
counting live entities). 15 tests assert on the accessibility tree.
Left: completion, hover and definitions in the UI (the client has them), the diff view,
a context menu in the file tree, creating and renaming files, terminal selection and copy, a
bundled monospace font on Android, mouse wheel scrollback in the terminal, a file watcher
(phase 3), the system clipboard (phase 3), and the week of real use.

Update 2026-12-01 (branch `night/app-platform`): the editor runs on the platform layer. `apps/taco` is `taco-app` on `taco-platform-windows` and `-android` like the gallery; its copy of the winit runner is gone. `UiShell` carries the system clipboard (the UI keeps its own copy; the shell fills it before a paste key and writes it back after a copy). `taco-app` gets the platform once per frame (`App::service`): a file watcher on the folders of the tree (created, removed and renamed entries rescan the tree; an open file without changes reloads, a modified one is marked "changed on disk" and the second Ctrl+S overwrites, "File: Reload from disk" takes the disk), the terminal on the platform PTY sized to the panel, and lifecycle lines in the status stream. The editor starts no language server on Android. The Android workspace folder is created by the app; a folder made by `adb` is unreadable to the app until `chmod -R a+rwX` (the cause of the invisible files; the status line says so now, the README documents it and `scripts/android-push.sh` does it), and the intent extra `folder` opens another folder. The activity rail draws Phosphor Thin glyphs through the text system instead of 1 px quads (bundled font, MIT). Checked on the Galaxy Tab A9+ (open files, Gboard keys, Backspace, hardware-keyboard copy and paste, external change and conflict by `adb push`) and in the Windows VM (UI Automation: tree, tab, external change, clipboard, terminal). Left: a TalkBack pass over the editor, the insets with a docked soft keyboard, `onPause` for sessions, Ctrl+C from a hardware keyboard while the soft keyboard is up (the keyboard deletes the selection).

Update 2026-12-01 (branch `night/desktop-polish`): desktop papercuts from daily use on Windows. The window has no system title bar on Windows: the top bar is the title bar (`Options::client_decorations`, winit `with_decorations(false)`), with minimize, maximize or restore and close buttons right of Save, a drag area (the empty part of the bar and the mark, `Window::drag_window`), a double click that maximizes, a 5 px resize border with the right cursors (`Window::drag_resize`, `set_cursor`), a 1 px border that disappears when maximized, and the title kept for the taskbar. The `Window` port gained drag, resize, minimize, toggle maximize, `is_maximized` and cursor; `UiShell` carries them (the UI asks through `Cx::request_window` and learns the frame through `Cx::chrome`). With a menu open, the pointer over another menu title opens that menu (`Element::on_hover_enter`), Left and Right move between menus, a click on the open title or Escape closes. The Rustaco mark replaces the text "TACO" in the bar, is the window and taskbar icon and the Android launcher icon (`taco-render` has an image primitive: a PNG is decoded once and resampled into the atlas at the size it is shown at). Ctrl+Delete and the other word keys work in the text area (tested against the accessibility tree); Shift+Delete, Ctrl+Insert and Shift+Insert cut, copy and paste in the text area and in fields (a change in `rustaco-input`). Left: Snap Layouts on hovering the maximize button (needs a window subclass answering `WM_NCHITTEST` with `HTMAXBUTTON` and handling the non-client clicks itself, so it is not cheap with winit 0.30), Alt+Space system menu, and Aero Snap by dragging the bar to a screen edge is left to the system's drag.

Update 2026-12-01 (branch `night/editor-work`): the editor features of daily work, part one. Completion: a list at the start of the word after a trigger character, a typed word or a word a soft keyboard commits, and on Ctrl+Space; filtered by Rustaco's fuzzy ranking while typing; Up, Down, Enter, Tab, Escape and a click; text and additional edits are applied as one edit; snippets are reduced to plain text with the first placeholder selected. The list is a floating card (`Element::floating`): it takes no focus and a press on it does not move the focus, so the IME and the soft keyboard of the text area are not disturbed. It is a list box whose selected option the text area names as its active descendant. Hover: after a half second of pointer rest, on Ctrl+K Ctrl+I and on a long press; the server's markdown is shown as plain styled text (headings, code blocks, wrapped paragraphs, bullets; inline markup is reduced to its text, so a code span is not drawn in the monospace font inside a paragraph); the message of a diagnostic under the pointer is part of the card. Definitions on F12 and Ctrl+click with a way back on Alt+Left, references on Shift+F12 in a panel. Diagnostics are underlined in the text (Rustaco decorations that move with edits, drawn with its wavy underline) and F8 and Shift+F8 step through them across files. Requests go through `Connection::request_async` and the answers are polled each frame, so a slow server never blocks one; an answer is used when the edits since the request only extended the word. The diff view is `taco_ui::widgets::diff_view` on Rustaco's line and character diff: unified or side by side, syntax colours, the changed words marked, unchanged stretches folded, a list of changes for assistive technology, F7 and Shift+F7, and per-hunk actions that the caller supplies (`HunkAction`: a label and a closure with the hunk index) so that the agents panel and the test explorer can use it with their own sources. The application opens it as a tab for "Compare with saved" (Revert) and for the files of `git status` (working tree against the index with Stage and Revert, the index against HEAD without actions; git is the command line program). `taco-fake-lsp` is a scripted server; `lsp.rust = "taco-fake-lsp:in-process"` starts it inside the application. Checked in the Windows VM (25 scenarios, 257 steps) and on the Galaxy Tab A9+ (24 scenarios, 249 steps, also a real screenshot with Gboard up and the list open); the suite found that the soft keyboard glue read the old text area's text into the command palette, fixed in `taco-platform-android`. Left: signature help, rename, code actions and formatting in the UI (the client has them), inline markup in the hover card, a context menu for the diff, the same view for a branch against its base (agents, phase 8), a horizontal scroll in long diff lines, and a blame or history view.

## Phase 4b: test explorer (M)

Editor feature B: running the tests of the user's own project from Taco. A plan; nothing of it
is implemented. It depends on phase 4 (panels, terminal) and uses phase 7 for remote runs, so
the first part (local runs, results panel) can land before alpha work on nodes.

- Discovery and running: `cargo test` and `cargo nextest` with structured output (`taco-exec`
  already parses libtest events), Gherkin features (cucumber) with the scenario tree and
  jump-to-step, and JUnit XML from other tools as a read-only importer.
- A results panel: a tree of suites and tests with status and duration, failed tests with their
  output linked to source (the diagnostics path rewriting of `taco-exec` applies), a filter,
  and an accessible list form like the diff view.
- Rerun: all, the failed ones, the test at the caret, a single scenario.
- Placement: a run is a task and goes through the bidding of phase 7, so a test run on the
  tablet executes on a node; the place of execution shows in the panel next to the result.
- Agents: test runs started by an agent (phase 8) appear in the same panel, marked with the
  agent and its branch.
- Taco's own features run in it: `tests/features` is the first project the explorer must read.

Status 2026-12-01 (branch `night/tasks-tests`): built and checked on the tablet (below). Tasks panel and test explorer are two bottom panels of `taco-app` (`tasks/`: `config` for `.taco/tasks.toml`, `model`, `sources`, `cucumber`, `view`). A task goes through the `TaskLauncher` port of `taco-node` (`launch.rs`): `LocalLauncher` runs the command in the project folder of a desktop without a group, `taco_node_runner::launch::NodeLauncher` hands it to the announcing loop of the app's own node (`Node::launcher()`), which bids, awards, relays the output of the node that runs it and reports the place, the "why here" record (including nodes that dropped out and why) and the exit state. The app asks its session for a snapshot first (unsaved buffers included) and announces the commit with the `refs/taco/<group>/wip/<branch>` ref; without a session it announces `HEAD`. A device with neither a group nor a PTY (a tablet without a node) shows a message instead. Output is read on the announcing side by `taco_exec::stream::StructuredStream`: cargo's JSON lines never reach the terminal grid (compiler messages are replaced by their rendered text), libtest events fill the results model, compiler diagnostics go to the Problems panel with workspace paths. Ctrl+C in the output grid or the Stop button cancels (Ctrl+C reaches the node's PTY, the kill follows after the grace period). The explorer lists tests found in the sources (`#[test]` functions with their modules, scenarios and steps of `tests/features`), shows status, duration, output and the panic location, opens the source of a test, a failure or a step definition, filters by name or status, runs all, failed, selected, the one at the caret and single scenarios, and imports JUnit XML. Checked on the Galaxy Tab A9+ (2026-12-01, `scripts/device-tasks-check.sh`, screenshots and the why-here record in `docs/tasks-check/`): the app's own node (`node/` in the configuration folder) and a headless `taco-node` on the Linux laptop formed a group; the project, a fake crate with a failing and a 60 s test, was a git checkout on the tablet whose session remote was a bare repository behind `git http-backend`, reached over `adb reverse`; `cargo test` pressed on the tablet was announced, the tablet's node dropped out (it excludes tests), the laptop won, fetched the session's snapshot (`snapshot fetched ..., cold worktree`) and ran it; the output arrived while it ran, the run ended with exit code 101 after 60.2 s on `laptop`, `fails_on_purpose` was listed as FAILED with `failed at src/lib.rs:16` and opened at that line, and Ctrl+C in the output stopped a second run 0.1 s after the key. Found on the way: a node on another machine needs `--project-remote PROJECT=URL` when the tablet's session remote is only valid there (the script maps `workspace`), and a project folder inside another Cargo workspace on the node fails (an artefact of where the check kept its files). Not done: the Windows VM (`taco-tray` as the second node) and the explorer run inside the VM.
Rust tests run as `cargo test -- -Z unstable-options --format json --report-time` with `RUSTC_BOOTSTRAP=1` (nextest: `runner = "nextest"`, not exercised); Gherkin runs use the project's own cucumber binary (`gherkin =` in `tasks.toml`, `--name` per scenario) and its text output is parsed. This repository's `.taco/tasks.toml` is the first project it reads (a unit test reads `tests/features` and the sources). Tests: `apps/taco-node/tests/launch.rs` (two nodes over loopback: output streams a few seconds before the end, cancel, no node), 2 scenarios in `remote_cargo_test.feature` (two devices and two nodes in one process: the tablet's app has no way to run anything but its node) and 6 in `test_explorer.feature` (they run on Windows too, since 2026-12-02). Left: the explorer groups tests by module and a coarse suite name instead of cargo binary names, nextest is not checked here, a desktop with a tray node announces nothing through it (the tray owns the key; the app runs locally).

Update 2026-12-02 (branch `night/hardening`): the Windows run of criterion 3 is done. The two features are not `@unix` any more and run on the Windows CI job (nothing in them needed the tag). The Windows VM ran `cargo test` for the group: the tray node in the VM (Rust from rustup, linked with the toolchain's `rust-lld` against the Windows SDK libraries cargo-xwin cached on the Linux laptop) took a fake crate announced by a headless `taco-node` on Linux; the output streamed while it compiled and ran, the run ended with exit code 101 after 62 s with `fails_on_purpose` and its place `srcib.rs:16:9` in the output, and a SIGINT on the announcer stopped a second run in 1 s (exit code -1073741510, cancelled). `scripts/windows-vm-cargo-test.sh`, evidence in `docs/tasks-check/windows-vm/`. The announcement had to be repeated twice before the VM answered (the first minute after the tray starts), which the script does. Not done: the same from the tablet's application to the VM (the tablet to the laptop is checked); the Explorer's tree in the VM window (the CI Windows run covers it headless). nextest ran once (cargo-nextest 0.9.152, MZ1): its tests are named `package::binary$test`, which the model now maps onto the tests found in the sources, an exact selection is a filterset (`-E 'test(=name)'`), and the six explorer scenarios pass with `TACO_EXPLORER_RUNNER=nextest`.

Update 2026-12-02 (branch `night/leftovers`): `cargo test` started from the Taco app on the Galaxy Tab A9+ ran on the tray node in the Windows VM (`scripts/windows-vm-cargo-test.sh --tablet`, `docs/tasks-check/windows-vm-tablet/`): the output streamed while it compiled (`running on vm`), the run ended with exit code 101 after 61.8 s on `vm`, `fails_on_purpose` was listed as FAILED with `failed at src/lib.rs:16`, and Ctrl+C in the output stopped a second run on the VM (exit code -1073741510, cancelled). The path: a UDP forward of the Linux laptop on all interfaces to the VM, the VM's address on the tablet as `<LAN address>:2224`, the git server for the snapshot on the LAN address; no relay. Found on the way and fixed: ConPTY broke JSON lines longer than the terminal width (200), so a failed test came out as "not run" on a Windows node; a Windows task now gets a 32000-column terminal. The "no answer" of the first minute is not a property of the first minute: in five probe runs with a headless announcer on the host (a fresh `taco-node --announce` every few seconds against the tray in the VM, 71 announcements) 3 of 5, 3 of 14, 14 of 16, 22 of 22 (with the host named by its LAN address in the VM's `peers.txt`) and 2 of 14 announcements got `no answer` from the first seconds on and in any minute, the VM's own gossip to the announcer kept arriving (the announcer listed two nodes) while its calls to the VM timed out (`no answer ... in time`, later `Unable to connect to remote`). That is a one-way path from the host to the VM through the QEMU user-mode forward, which also carries the VM's calls to the same host port; the announcer in the tablet run and in the app is a long-running process on the LAN and was answered at once in both runs that had the forward set up correctly. It was not traced to a line of `taco-node`/`taco-net` (the connection cache, the 3 s call timeout and the node's start were read for it); the open suspicion is the way QEMU's slirp pairs UDP flows that go both ways between the same two ports. A bridged or tap network for the VM would remove it; the script keeps repeating the announcement. The agents panel keeps its three visible requests and now follows Tab into the clipped rows (`agents_panel.rs`), covered by a headless test with six requests and shown on the VM and the tablet (`docs/screenshots/*-agents-6-*`, `*-7-*`).

Update 2026-12-26: up to 4 tasks run at once locally (1 at a time through a group node), up to 16 wait in the queue, and the last 20 ended runs are kept (full grid for the newest 5, last 200 rows for older ones). Stop or Ctrl+C cancels the active run in view or removes the selected waiting run and the rest of its plan; when an ended run is in view, Stop does nothing. In the list of runs, Up, Down, Page Up, Page Down, Home and End move through active, waiting and ended runs.

Check: the tests of this repository run from the tablet on a node, the failed ones are listed
with their source lines, and "rerun failed" runs only those.

## Phase 5: identity and networking (M)

- `taco-identity`: the group key, device keys, the signed device list, pairing by QR code,
  revocation as a signed entry, encryption to the group's devices (age).
- `taco-net`: iroh transport addressed by device key, direct connections and the relay as a
  strategy; encryption, compression, reconnection and logging as decorators; the peer list
  in `refs/taco/<group>/peers`; a configurable own relay.
- `Workspace` over the network: the remote proxy of the local `Workspace` trait.

Check: the tablet joins the group by scanning the desktop's QR code; the two exchange
signed messages directly at home and through the relay from outside; a revoked device is
refused.

Update 2026-12-02 (branch `night/encrypted-traffic`): the traffic between machines is encrypted on every path and a recording of it is part of the tests (`tests/features/encrypted_traffic.feature`, 10 scenarios; the paths, what protects each and what does not are in `docs/security.md`). The audit found two paths that were not: the pairing on the local network (`taco-app` `pair`, a TCP port on all interfaces) sent the signed join request with its one-time token, the device name and the signed group state in clear (only the group key inside the grant was encrypted, to the new device), and it answered anyone who connected; and the session remote accepted any `http://` URL, so a snapshot (plain git objects) and the `Authorization` token could cross a network unencrypted, also for the remote a task names (that URL comes from another device and went to `git fetch`, which also runs a program for `ext::` URLs). The iroh paths (tasks, output, gossip, language servers, agents, the browser's working tree) were already QUIC/TLS with the device key as the endpoint key and a server that answers only keys in the signed list on the connection and on every request; the relay carries QUIC packets only. Fixed: every frame of the local pairing is sealed with XChaCha20-Poly1305 under keys derived from the token in the code (`taco_identity::pairchannel`, no key exchange needed because the token is 256 random bits); a frame not sealed with it gets no answer and does not use up the code; the loopback address in a code opens no port to the network. Session remotes and the remote of a task must be `https://`, `ssh://`, `user@host:path`, a place on this machine or plain `http://` to a loopback address (`taco_session::git::check_remote_url`, checked in both store adapters and before `git fetch`/`ls-remote` in `taco-node`); `git://`, `ftp://`, `ext::` and `helper::` are refused, and the smart HTTP client takes no redirect from `https` to `http`. Decision: the snapshot is not encrypted before the push, because nodes `git fetch` it and the remote's own tools read it; the remote is trusted with the code and the connection to it is encrypted. The acceptance scenarios record the bytes with a TCP proxy: the pairing exchange, and task output chunks between two nodes that have no IP transport and reach each other through an iroh relay running in the test process on plain http (so the proxy sees what a relay sees), plus a control that finds the marker in plain text through the same kind of proxy; a device outside the signed list, a revoked device and a key other than the one dialed are refused or not answered; the bundle server gives out only bundle files. Plain static bundle over `http://` stays (nothing private passes it; the node warns when `--web-listen` is not loopback). Not done: a session push over a real https server is not recorded (the transport is rustls through ureq or the git binary, not Taco code); `scripts/windows-vm-cargo-test.sh` fetches the snapshot over plain http on a LAN address and needs an ssh/https remote or a tunnel before it runs again (marked in the script); the git binary's own redirect handling is not restricted.

Update 2026-12-02 (branch `night/internet`): three things the owner approved for going beyond one network, and a run over the real internet (`docs/internet-check/`, `scripts/internet-check.sh`, `tests/features/internet.feature` tagged `@internet` so no CI job runs it). (1) The peer list in `refs/taco/<group>/peers` is age ciphertext for the devices the group admits (`PeerList::to_encrypted`/`from_stored` in `taco-net`, `apps/taco-node/src/peerlist.rs`), each record still signed inside the encryption and checked after decryption; a blob in the plain encoding of earlier versions is still read for one version and replaced by the next publish; a device that is not a recipient (it joined after the last publish) reads an empty list until another node publishes. A scenario in `encrypted_traffic.feature` reads the blob of the ref with `git cat-file` and finds neither the marker, the relay URL nor the IP addresses (as text and as bytes), with the same list unencrypted as the control. (2) A relay of your own: `RelayChoice::parse` and the file `relay` in the group directory (`public`, `none` or URLs; empty means public) next to `--relay`, the Taco app's node reads it too (it only knew "a file means public" before), `--paths relay` (no IP transport at all, calls through the relay only), log lines that say which path a connection uses (`path to <device>: relay ...`, `direct ...`), and `docs/relay.md` with the `iroh-relay` 1.5.0 configuration (TLS, QUIC address discovery, an allowlist of device ids, limits per client) tested locally. Decision: the default stays `public`; a group writes its own URL into `relay`. Found: `access.shared_token` of `iroh-relay` cannot be used by Taco 0.1, because iroh 1.5 does not send the query of a relay URL (the right token in `relay=http://host/?token=...` was still refused); `access.allowlist` works (two nodes of one group through a relay that listed both, and a refusal when one was left out). (3) A token for the session remote can come from a file (`session.token_file` in `machine.toml`) because a tablet cannot set environment variables, and the app's node reads the peer list from the remote named in `machine.toml` (`session.remote`), so a device with only a token and a URL finds the others. The company relay is not running: the binary and a system user are on the VPS, but exposing it needs a Caddy block, a firewall rule for UDP 7842 and a certificate, and the permission check of the session refused the edit of the production `Caddyfile` (`docs/relay.md` has the three additions, how to undo them and the unit file). Run over the internet with the public relays (the Linux laptop and a headless node on the company VPS, a private repository on the company Forgejo as the meeting point, fake data): `cargo test` announced on the Linux laptop ran on the VPS node in 7.0 s from the start of the announcing node to the exit (the test itself took 3.1 s; the output arrived over 2.0 s, line by line), the call moved from the relay to a direct path to the VPS; with `--paths relay` on the announcing side it took 7.8 s and stayed on the relay; a session handover through the git remote (A stopped, B on the VPS opened it) took 11.6 s from the release of the lease to the file on the VPS (2.5 s of it from the start of the node on the VPS to the session open); headless Chromium on the Linux laptop paired with a node on the VPS through the public relay, opened a file, saved it (the file on the VPS had the text) and showed the two problems rust-analyzer on the VPS reported, in 7.3 s; the peers ref on the git host was 1473 bytes of age ciphertext with no readable address. The session handover does not use iroh at all (the lease and the snapshots are refs on the git remote), so "through the relay with direct paths blocked" applies to the task, gossip and editor paths and not to it. `scripts/windows-vm-cargo-test.sh` runs again: the snapshot reaches the VM through an ssh reverse forward and the tablet through `adb reverse`, every machine fetching from `http://127.0.0.1:PORT/...`, which the session code accepts; run 2 repeats the announcement like run 1 (the one-way UDP path of QEMU's user networking above). Not done: the tablet's own run (it needs an APK that contains the token file, so it waits for the next preview build; see the next update), Firefox for the browser run (headless Firefox needs a display and the laptop has none), the company relay, `access.http` of the relay.

Update 2026-12-03 (branch `night/internet-evidence`, after the update above): the tablet's part of the internet check, and what it found. The preview build `0.0.0-preview.20261203.11` (release signed, listed in `preview.json`, built from a branch that already had the change above) was installed on the Galaxy Tab A9+ after `adb uninstall` of the debug-signed one (`adb install -r` over the second build kept the signature). With `session.remote` the https remote of the check and `session.token_file` pointing at a file in the app's folder, a tap on "Run all" in the Taco app announced `cargo test`, the node on the company VPS ran it ("cargo test: exit code 0 after 3.0 s on vps", the "why here" record names `vps`, 15.3 s from the tap to the end, the path moved from the relay to a direct one), and a session handover between the Linux laptop and the tablet over the same remote worked both ways (the file written on the Linux laptop was on the tablet 16.6 s after the lease was released there, app start included; text typed in the app and released with "Session: Release session" was on the Linux laptop 7.6 s later). The app is driven through its accessibility tree by `scripts/tablet-ui.py` (`scripts/internet-check.sh tablet`, `tablet-handover`); the screenshots and logs are in `docs/internet-check/tablet/`, and the same checks over a git server on loopback (`adb reverse`, `ssh -R`) in `docs/internet-check/tablet-tunnel/`. Found: the node inside the app could not read or publish the peer list, because it ran `git`, which Android does not have (`peer list: session store unavailable: cannot run git`). `PeerRemote` now uses smart HTTP when there is no `git` binary (`RemoteSpec::http`), with a test against `git http-backend` that also has a `git` node and an HTTP node read each other's records; the preview build above predates it, so in the run the tablet and the VPS were told each other's relay in `peers.txt` (`TABLET_PEERS=list` in the script leaves the files out for the next build). Also added: `network.relay` in `group.toml` or `machine.toml` as the relay setting of the app's node (the file `relay` wins), so a group can carry its relay in the shared group settings. `scripts/windows-vm-cargo-test.sh` ran on the VM to the end (PASS, `docs/internet-check/windows-vm-cargo-test.txt`): run 1 listed the failed test with its line, run 2 cancelled the long test 0 to 1 s after Ctrl+C; run 1 was answered at once and run 2 needed its announcement repeated three times, the one-way UDP path of QEMU's user networking described in the update of `night/leftovers`, so the script now repeats both up to six times. Not done: the company relay (see the update above), Firefox for the browser run, `TABLET_PEERS=list` on a build with the fix.

Update 2026-12-03 (branch `night/company-relay`, after the update above): the company relay runs at `https://taco-relay.object.pl/` (`iroh-relay` 1.5.0 as `taco-relay.service` on the company VPS, HTTPS through Caddy on 443, QUIC address discovery on UDP 7842, certificate copied from Caddy daily by `taco-relay-certs.timer`; units, undo steps and limits in `docs/relay.md`). Owner decisions: company groups put `network.relay = "https://taco-relay.object.pl/"` into their group settings (the default in the code stays `public`), and the relay stays open to anyone who knows the URL, protected by the per-client limits (no `access.allowlist`; the VPS has a large transfer allowance and the owner watches the usage). The internet check ran again through it (`docs/internet-check/company-relay/`): `cargo test` from the Linux laptop on the VPS node took 9.8 s in auto mode (moved from the relay to a direct path) and 10.6 s with `--paths relay` (relay throughout, output over 2.0 s), headless Chromium paired, saved and got rust-analyzer's two problems in 11.4 s, and every node logged `path to <device>: relay relay:https://taco-relay.object.pl/`; the node's published addresses included its router's public address, learned from QUIC address discovery. The tablet (preview build `.12`, which has the peer list without `git`, so no `peers.txt`) ran `cargo test` on the VPS in 15.4 s with the relay as the file `relay` and in 18.8 s with `network.relay` in `machine.toml` (the first attempt of that run got "no node ran the task" because the VPS node had just started and did not yet know the tablet; the second passed), and the tablet-the Linux laptop handover took 17.5 s and 4.5 s. Times are within a second or two of the public relays', except the git-based session handover (21.2 s against 9.6 s, one run, cause not traced; it does not use the relay). The relay's journal shows no restarts and 17 `Connection did not reach established state within timeout` errors in 20 minutes from connections that never finished the upgrade (source unknown). The test repository and its token were deleted. Not done: Firefox for the browser run, `access.http` of the relay, the cause of the slower handover.

## Phase 6: sessions (L)

- `taco-session`: the `SessionStore` port with the git adapter (D2): snapshot chains in
  `refs/taco/<group>/wip/<branch>`, the encrypted UI state, the lease as a state machine
  (released, held, cut, forked).
- Every write of a snapshot and the session goes with the lease in one atomic conditional
  push, judged as a whole: any `ng` line or a non-zero exit means nothing changed (GitHub
  reports `ok` for a ref it rolled back).
- Snapshots after 1.5 s without typing and on sleep, close, focus loss and Android's
  `onPause`; changed files only; a queue while offline.
- Handover: release on close, take over with the "wait or take" choice, the cut device
  turning read-only and saving to `fork/<device>-<date>`.
- The private session repository: offered when others write to the project repository.
- Node sessions (spec 6.4) as the second kind, used by agents and the browser.

Done on `night/session`, tested against `git http-backend` (`crates/taco-session/tests/session.rs`):
snapshot chains with signed commits (changed files only, `.gitignore` respected, unsaved buffers
included), the lease as a state machine in a signed document, the encrypted session document,
atomic lease + snapshot + session writes, release, take over, the cut device's fork branch, work
on a fork without the lease, the snapshot policy as a strategy on an injectable clock, the offline
queue, fetch for both adapters (a pack reader with deltas), detection of other writers and the
choice of the session remote, and the `Coordinator` API with a versioned status log. The
coordinator speaks to identity only through the `GroupCrypto` trait.
Wired on `night/wiring`: `IdentityCrypto` (`taco-session/src/identity.rs`) is `GroupCrypto` on
`taco-identity` (the device key signs under the context `taco/session/1`, the signed device list
decides who counts and who is revoked, age encrypts to the current members). The fake stays as the
second implementation of the trait; `tests/identity_session.rs` runs handover, the cut device's fork
branch and a revoked device on real keys. The runner that hosts the coordinator on its own thread and
calls `tick` is `apps/taco-node` (`session_host.rs`). On `night/remote-exec` the host got its first test
(`apps/taco-node/tests/session_host.rs`: real keys, a bare repository as the remote; one host pushes a snapshot and
releases the lease, a host on a second device opens the session and has the file) and the test found a bug: the node
staged objects in a separate bare repository, so a snapshot whose parent is the project's `HEAD` could not be pushed.
The host now uses the project's own git directory. `snapshot_now` returns the snapshot's commit id after the push.
Wired into the editor on `night/app-sessions` (`taco-app`: `session.rs`, `session_app.rs`, `identity.rs`, `pair.rs`):
the coordinator runs on its own thread per workspace, fed by the editor (unsaved buffers, tabs, carets,
scroll and layout as UI state, a snapshot on save and on pause, the idle snapshot from the coordinator's
tick); an open restores files, unsaved buffers as modified tabs, tab order, carets and scroll, and shows
conflicts as the session's buffer plus a read-only copy of the local file; the "wait or take or open a fork"
dialog; a device that was cut turns read-only, saves to `fork/<device>-<date>` and carries on there; status bar
and palette commands (release, take, open fork, snapshot, state); pairing on the local network with a QR code
(image) and a typed code (`Pair a device`, `Join a group`). Tests with two application instances against
`git http-backend` (`crates/taco-app/tests/sessions.rs`): handover with the time measured, the cut-off device
on a fork branch, pairing through the dialogs.

Left in phase 6: the private-repository offer; a token for the session
repository in the platform keystore (the runner reads `TACO_SESSION_TOKEN`), SSH remotes and Forgejo
with the new adapter; pushing `HEAD` to a private session repository that lacks it; node sessions
(spec 6.4); a periodic look at the
lease, so an idle device that was cut off learns it before its next write; the OS credential store for
the token (an environment variable until then).

Run across real devices on 2026-12-01 (the Linux laptop: the Windows VM `taco-win11` as the desktop, the Galaxy
Tab A9+ over adb, a bare repository behind `git http-backend` on the LAN, fake project data; screenshots in
`docs/session-check/`): pairing by the code typed on the tablet (the VM showed the QR code and the text),
the tablet asked "wait or take" and waited; the VM window was closed and the tablet showed the same three
tabs, the unsaved buffers, the caret and the scroll 5.4 s after the close request (the VM's task
scheduler starting the close, the tablet's 2 s wait poll and the release included); the tablet's Wi-Fi was
switched off, text typed offline, the VM took the session over, Wi-Fi came back and the tablet's queued
push met the new lease: it saved its work on `fork/<device>-<date>` 9 s after Wi-Fi returned (the 5 s retry
included) and the VM's chain had not changed. Criterion 2 and criterion 7 hold in these cases; neither is
checked across a night of daily use, which the criteria ask for.

Check: the alpha criteria 2 and 7: edit on the desktop, close, continue on the tablet in
the same state; cut the desktop off the network, take the session on the tablet, reconnect
the desktop and find its work on a `fork/` branch.

## Phase 7: nodes and remote execution (L)

- `taco-node`: one binary on every machine (D3), capabilities and load by gossip, tasks by
  Contract Net: announce, filter, offers, award.
- The filter chain: project policy (`.taco/policy.toml`), machine labels, pins, required
  system and toolchain, exclusions of work kinds per machine (spec 7.2), machine rules
  ("only on mains power", "do not wake"). The scoring strategy with the warm `target/` as
  the largest weight; bidding profiles.
- `taco-exec`: tasks on immutable snapshots; a warm worktree per session with `target/`
  and sccache; PTY and ConPTY streams with Ctrl+C and exit codes; test events from
  structured output; compiler diagnostics with paths rewritten to the workspace; artifacts;
  port forwarding.
- Language servers as long-running services on a node for weak devices and the browser.
- The "why here" view and the place of execution shown with each task.

Check: alpha criterion 3; a machine excluded from builds sends no offer and the "why here"
view says so; a task whose node disappears is announced again.

Local core done on `night/node` (in-process transport, no network yet): task model, PTY runner,
test events, diagnostics, artifacts (`taco-exec`); `.taco/policy.toml`, machine settings and the filter
chain (`taco-policy`); capabilities, scoring strategy, profiles, bidding, pins, re-announcement and the
"why here" record (`taco-node`).

Wired on `night/wiring`: gossip, bids, awards and reports travel over iroh (`taco-net/src/contract.rs`,
`ContractNet`, the second implementation of the node `Transport` next to `InProcessHub`); the members are
the peers that answered within the gossip time to live, so `Scheduler::reap` announces again the tasks of a
node that vanished (tested with three nodes in one process over real endpoints, `tests/contract.rs`).
`apps/taco-node` is the headless process of decision D3: it binds the endpoint, gossips, answers bids, runs
awarded tasks through `taco-exec` in the `--repo` checkout and keeps session pushes going.
Done on `night/remote-exec` (tests with two and three nodes in one process over real iroh endpoints on loopback,
`apps/taco-node/tests/`, and a check between a Windows laptop and a Linux laptop on the LAN with relays off):
- Tasks run on immutable snapshots. A task carries the commit id and a `SnapshotSource` (the project's session
  remote and, for the session's snapshot chain, `refs/taco/<group>/wip/<branch>`); a node may map a project to a
  remote of its own (`--project-remote P=URL`, a path that is valid on that machine). The node fetches the commit
  into a worktree per project under its group directory (`work/<project>`), checks it out detached, removes what
  the snapshot does not have and keeps ignored files, so `target/` survives between runs; sccache is used as
  `RUSTC_WRAPPER` when it is on the `PATH`. `--snapshot wip` asks the announcer's session host for a snapshot of
  the working state first (unsaved buffers included) and runs that.
- Output streams to the announcer as it is produced: raw PTY or ConPTY bytes in numbered chunks (batched while a
  call is in flight, resent unchanged if not acknowledged, repeats dropped by number), escape sequences included;
  the client decides what to do with them (the node binary writes them to its terminal, the UI would feed the vte
  model of `taco-term`). Ctrl+C on the announcer sends `Cancel`; the node writes Ctrl+C to the terminal and kills
  the process after a grace period (5 s by default); the report carries the exit code and `cancelled`. A node that
  cannot reach the announcer for 30 s cancels the task.
- Peers come from the signed list in `refs/taco/<group>/peers` (`apps/taco-node/src/peerlist.rs`, on `taco-net`'s
  `PeerList`): every node publishes its own record, reads the others' every 5 s and drops records that do not
  verify against the group's device list. `peers.txt` stays as a bootstrap and wins for a device in both.
- The cold-cache estimate rests on measured history: the announcer keeps samples per project and kind of work
  (`taco_node::history`, `history.txt` in the group directory), normalised to the 8-core reference machine, and puts
  a warm baseline and a measured cold factor into the announcement. Without a history the old defaults apply.
- Criterion 3 on two real machines (a Windows laptop and a Linux laptop, LAN, relays off, an `ssh` remote for the
  snapshot): `cargo test` of a small crate ran on the Linux node from a pushed snapshot and from the session's wip
  snapshot with an unsaved edit, one line of output per second arrived one second apart, the second run found a
  warm worktree, and a Ctrl+C typed on the Linux announcer ended the run on the Windows node. Not yet from the
  tablet, and not with failed tests listed (the UI part).

Left: the worktree is per project, not per project and session; the snapshot commit is not checked against the
announcer's signature (any group member may announce, and the task is a command anyway); the executor does not collect artifacts, and the
structured events (test events, diagnostics) are not forwarded: the announcer gets the bytes and can parse them
itself; Ctrl+C under ConPTY on Windows did not stop `cargo test` on
its own, the kill after the grace period did; the check between two machines had Ctrl+C from a real keyboard
path only in the direction Linux announcer, Windows node (a Windows announcer cannot be sent Ctrl+C from a
non-interactive session; the integration test cancels through the shutdown future); a failed `ssh` read of the peer
list is retried but each poll is two or three connections; port forwarding, the UI
views, the Windows and Android power probes, pairing from the node binary (QR) instead of `enroll`.

Done on `night/tray-node` (2026-12-01), step 3 of the alpha plan:
- The node is a library part, `taco_node_runner::node::Node`: it hosts `run` on a thread and runtime of its own and gives
  a status (group, peers that answered gossip, running tasks with a "why here" line, warm projects, language servers),
  `set_paused`, `lsp_connector` and `stop`. The runner logs through a `Logger` (standard error, a rotating file, the last
  lines in memory) instead of printing, and the arguments of `taco-node run` live in `cli` for both binaries. A paused
  `NodeAgent` declines every announcement with the owner as the reason.
- Decision D3 is built: `apps/taco-tray` is the node as a tray process on Windows (tray-icon 0.26 over muda, `windows-sys`
  for the message loop and the per-user `Run` key; no console window in a release build; the programs the node starts itself are started with
  `CREATE_NO_WINDOW`, because a console of its own, even a hidden one, opens a Windows Terminal window on a default Windows 11). Tooltip and menu show the state; the menu pauses the intake,
  opens `machine.toml` (exclusions) and the log, switches the start at login on and off (off by default) and quits. One tray
  per group directory. Off Windows the same binary runs headless; `taco-node run` is what a systemd user unit starts (the unit
  is in the README, installed by nobody).
- Language servers as services on a node (spec 7.3): the service `taco/lsp/1` carries the byte stream of the protocol over
  request and response with offsets (a lost request or answer is repeated without loss or duplication), the node runs the
  server in the project's warm worktree (the snapshot named by the client, or the worktree as it is), rewrites `file://` URIs
  and root paths both ways between the client's root and the worktree (a Windows root against a Linux worktree included), answers
  `initialize` from its copy and replays the last diagnostics to a client that comes back, and stops a server nobody has
  attached to for two minutes. `lsp.rust = "node:<name>"` or `"node:auto"` in the editor picks a node by name or by bidding for
  `WorkKind::Lsp` (the warm worktree weighs most; an excluded or paused node sends no offer) through the `LspConnector` port of
  `taco-node`; desktops fall back to a local process, and on Android `node:auto` is the default once the app hosts a node
  (`apps/taco/src/node_link.rs`, from `node/` in the app's configuration folder).
- Tests: unit tests for framing, path rewriting, the wire messages, the log, the menu text and the autostart command line; on
  two nodes over iroh on loopback with a scripted server (`taco-fake-lsp`): paths and diagnostics in both directions, the file the
  server reads from the snapshot, an unsaved buffer over `didChange`, reuse of the server by a client that comes back, the
  idle server being stopped, the node chosen by bidding, a paused or unknown node, a missing program; a link that loses requests
  and answers (60 edits, none lost, none repeated); the `Node` library without a tray (status with peer, running task, warm
  project, pause and resume).
- Checked on real systems (2026-12-01): a headless `taco-node` on a Linux laptop served rust-analyzer 1.100.0 for a crate with a
  type error to the Galaxy Tab A9+ over the home network: the app hosts its node (group copied in with `adb run-as`), picks the
  laptop by bidding, and the Problems panel lists "mismatched types" and "expected due to this" at `src/main.rs:2`, in the
  tablet's paths (the handshake takes 20 to 60 ms; `lsp_probe` from a second device gives the same diagnostics). `taco-tray.exe`
  in the Windows 11 test VM shows the Rustaco mark in the notification area, the tooltip "Taco node vm: 1 peer online, 1 task
  running" and the menu with the group, the peer, the running task and its "why here" line; it bid for a task announced from the
  Linux laptop (which excluded that kind of work), fetched the snapshot over HTTP into a cold worktree, ran a 60 s `ping` under
  ConPTY, streamed the output back and reported exit code 0. No console window appeared while `git` and ConPTY ran. The checks
  found five faults, all fixed: no `INTERNET` permission in the Android manifest (the node could not bind), a project folder inside
  another repository taking that repository's `HEAD` as its snapshot, the reader thread of the client keeping a session open
  forever, a console allocated by the tray opening a Windows Terminal window (replaced by `CREATE_NO_WINDOW` on the programs the node
  starts) and the VM lacking `git` (the node needs it on the `PATH`). Under heavy load on the host the QEMU UDP forward to the VM
  dropped the first handshake, so an announcement got "no answer" within its 3 s call timeout in three of eight runs; the runs with
  an idle host succeeded.

Left in phase 7 after this: the snapshot a language server sees is the commit the client's folder is at (HEAD), so saved but
uncommitted changes in files that are not open reach the server only when the session's snapshot is used; the server of
another device and project is not shared (one server per device, project and program); a server is not moved to another node
when its node vanishes (the client sees the end of the stream and the editor starts over); the allowlist of language servers
is closed (only `rust-analyzer` unless `[lsp] programs` in `machine.toml` or `--lsp-program` say more; bare names on the node's `PATH`, no
arguments from the client), so a server that needs arguments needs an owner's wrapper on the node; the tray has no "why here" history window; a Windows service.

## Phase 8: agents (M to L)

- `taco-agents`: ACP version 1 with a layer for version 2; the agent as a process on a
  node, in its own worktree on `agent/<name>`.
- The agents panel across all nodes (status, task, changed files, tokens and cost); the
  approval inbox (automatic policy first, then the user, approvals only from the group's
  devices); notifications on the other devices; review of an agent's changes in the diff
  view; agents' builds and tests through the bidding.

Check: alpha criterion 4.

Local core done on `night/agents` (no UI, no network): `taco-agents` has the ACP version 1 client over
JSON-RPC on stdio behind a `Dialect` trait, the agent as a child process in its own worktree on
`agent/<name>`, the status model (status, task, changed files from the protocol and from git, tokens and
cost where the agent reports them) with a versioned event log, and the approvals inbox: the automatic
policy (`[agents]` in `.taco/policy.toml`, `taco-policy`) answers first, then a decision signed by a
device of the group's signed device list, bound to the request by a nonce. Tested with a scripted ACP
agent and real git worktrees. Left: the agents panel, notifications on the other devices, the diff view
review, routing an agent's builds and tests through the bidding, placing the agent on a node through the
filter chain, the ACP version 2 dialect, running the real Claude Code, Codex and Gemini adapters, the
file system and terminal methods of ACP, the agents of other nodes in one panel (needs `taco-net`).

State on 2026-12-01 (branch `night/agents-ui`): the agents run on nodes, are seen and answered from other devices, and the
check of alpha criterion 4 passes, headless in CI and by hand with a real Claude Code on the Galaxy Tab A9+.
- Agents on a node (`taco-agents::host`): `AgentHost` owns the agent processes in worktrees on `agent/<name>`, the approvals
  inbox and a thread that drives all agents; no editor window is involved. A device names an agent kind and a repository, never a
  program or a path: the node's `[agents.repos]` and `[agents.kinds.<name>]` in `machine.toml` map them (`taco-policy`
  `AgentSettings`). The service `taco/agents/1` (`taco-agents::wire`, postcard over the node's request and response transport,
  members of the group only) offers info, list, activity lines, pending requests with the proposed edit, start, stop, prompt,
  cancel, a signed decision, the review of a branch and its acceptance. A decision is a `Signed<ApprovalDecision>` that the inbox
  opens against the group's device list again, bound to the request by its nonce: a device outside the group, a forged nonce and
  a replayed decision are refused. A node that hosts agents adds the label `agents` to its machine labels, which gossip carries,
  so other devices list the hosts without asking every node. `apps/taco-node`: `agent_service` (the handler),
  `agents_client` (`NodeAgentsConnector`: hosts by label, `place` by bidding for `WorkKind::Agent` and the filter chain,
  or a pinned node). The editor knows only the `AgentsConnector` port; the second implementation is `InProcess`.
- Review (`taco-agents::review`): the agent's branch against the merge base with the branch checked out in the repository,
  with the worktree staged first so that uncommitted work is part of it; the two sides of each file; accept commits the work on
  the agent's branch and merges it with a merge commit into the checked out branch after two presses, refuses a repository with
  uncommitted changes to tracked files and aborts a conflicting merge, so a failed accept changes nothing; keeping the branch is
  doing nothing. Per-hunk actions are not used: a change is taken whole.
- The agents panel (`taco-app::agents_panel`, `View: Show agents`, `Ctrl+Shift+A`): agents of all nodes with status, task,
  branch, changed files, tokens and cost; a start row (name, task, node by bidding or pinned, agent kind, repository);
  prompt, cancel and stop; the approval inbox with Allow once, Reject and Show diff; a badge in the status bar and a line in the
  status stream when a request arrives; Review changes opens the branch in `taco_ui::widgets::diff_view` in place of the
  editor, with a list of files, and Accept changes (second press confirms). The request carries the edit as ACP `diff`
  content (Claude Code sends the replaced and the new snippet of an Edit, not the whole file). Polling once a second; no
  system notification (`Platform` has no such service yet) and no Android notification through JNI.
- Devices: `apps/taco` starts the app's own node from `node/` in the configuration folder on every system now (it was Android
  only), hands the editor its `AgentsConnector` next to the `LspConnector`, and uses the node's key to sign decisions when the
  editor has no identity folder of its own.
- Real Claude Code (decision D4): `@agentclientprotocol/claude-agent-acp` 0.113.0 (Apache-2.0; the successor of
  `@zed-industries/claude-code-acp`, which npm marks as renamed) runs as the agent kind `claude`. It starts in an auto mode in
  which it edits and runs commands without asking, so no request reached the inbox; the dialect now puts a new session
  into the mode `default` with `session/set_mode` when the agent offers it, and what may happen without asking is the project's
  `[agents]` policy. Run on the Linux laptop (Claude Code 2.1.311, signed in on the machine, never by this work) with a headless
  `taco-node` hosting it on a fake crate: the request of the Edit arrived on the tablet over the home network, the proposed edit was
  shown, Allow once on the tablet let the edit land in the worktree on `agent/claude4`, the review listed `src/lib.rs` in the diff
  view and Accept changes merged it into `main` of the fake crate. The same feature passed in the Windows 11 VM (taco-win11) against the same node
  (`scripts/agents-devices.sh`, `agent_devices.feature`; screenshots in `docs/screenshots/`, `tablet-*` and `vm-*`).
- Second agent, Kilo CLI (decision D4): `@kilocode/cli` 7.4.22 (MIT; a fork of OpenCode, also MIT) runs as the agent kind `kilo` with
  `kilo acp`, on one local OpenAI-compatible model (a vLLM endpoint on a machine of the home network, model id `qwen`, Qwen3.8-Flash-Next,
  409600 tokens of context), with no API key, no Kilo account and no cloud provider. Its configuration, data and cache are in the run
  directory (`HOME` and `XDG_*` in the kind's `env`), and telemetry, session upload, the model list fetch and the update check are off.
  The ACP dialect needed no change: Kilo has no `modes` in `session/new` (the mode is a config option, and it asks according to
  `permission` in its config, which the script sets to `ask` for edits and commands), it sends the edit as `diff` content in
  the permission request, uses the option ids `once`, `always` and `reject`, and asks the client for `fs/write_text_file` after an approved edit, which Taco
  answers with "method not found" and Kilo writes the file itself. A unit test (`kilo_sessions_permissions_and_updates_decode`) keeps the
  messages as Kilo sent them. The same flow as for Claude Code passed on the Galaxy Tab A9+ and in the Windows 11 VM against a headless
  `taco-node` on a fake crate: the request of the edit arrived, the proposed edit was shown, Allow once let it land in the worktree on `agent/kilo-...`,
  the review showed `src/lib.rs` and Accept changes merged it (`tests/features/agent_devices_kilo.feature`, tag `@agents-device-kilo`, no
  headless tag so CI skips it; `AGENT=kilo scripts/agents-devices.sh android|windows`; screenshots `docs/screenshots/kilo-tablet-*` and
  `kilo-vm-*`, the log in `docs/screenshots/kilo-run.log`). The model called the tools reliably in the runs of this check (read, edit, and a
  `cargo test` that the task text now forbids so that the flow has one request); a run is a handful of runs, not a measure of the model.
  `docs/agents.md` has ready `[agents]` entries for both agents with their licences.
- Tests: `taco-agents` (31 unit, 20 + 4 integration: the wire, the host with the scripted agent and real worktrees, an outsider,
  replay, a forged nonce, a dirty repository, a conflicting merge, the asking mode), `taco-node-runner` `tests/agents.rs` (two nodes
  over iroh on loopback: found by label, placed by bidding, a request on the other device, a signed decision, review and accept on
  the node), the Gherkin feature `agent_approvals` without `@pending`: five scenarios on the headless driver (a node of the
  process hosts the scripted agent, a second node and an application instance are the tablet): a request reaches the tablet and
  its approval lets the agent continue, an edit waits and lands in the worktree only, a device outside the group cannot approve,
  the review lists two files and accepting merges them, an agent started from the panel is placed by bidding.
- Left: routing an agent's own builds and tests through the bidding (ACP terminal methods), the file system methods of ACP, the
  ACP version 2 dialect, Codex and Gemini CLI (configured the same way as the two agents above, not run), agents surviving a node restart (the worktrees and branches do), per-hunk
  accept, system notifications, `Cargo.lock` and other files an agent makes are part of the review unless the project ignores
  them, a request of several tool calls shows only its first two rows, the diff of a proposed edit shows the snippet Claude Code
  sends, the wasm32 build of the browser client was not run for this branch (no clang on the Linux laptop; the new code is plain std and is only
  reached when a connector is set). Whole workspace on the Linux laptop: 551 tests passed, the acceptance suite 41 scenarios and 364 steps, clippy and
  `cargo deny check` clean.
- Claude Code without Node.js, a spike (`night/claude-rust-spike`, `docs/claude-adapter-spike.md`): `crates/taco-agent-claude` is an ACP agent in Rust that starts the user's own `claude` in headless mode (`-p`, stream-json in and out, a `PermissionRequest` hook for approvals, `--resume`). Prompt, streaming, read, edit and shell approvals, cancel and resume ran against Claude Code 2.1.311 on the Linux laptop, once through `AgentHost` to review and accept. Nothing installs or builds it for a release. Verdict: keep the npm adapter as the default and offer the Rust agent as an optional kind for machines without Node.js; `--mcp-config` is refused where managed settings set `disableSideloadFlags`, which is why approvals use a hook.

## Phase 9: the browser client (M)

- The web build of `taco-app` connecting through the relay to a node session; editing,
  LSP and tasks on the node; the ARIA mirror from phase 3.

Check: alpha criterion 5.

State on 2026-12-01 (branch `night/browser`, `docs/web.md`): the check passes. `apps/taco-web` is
`taco-app` on `wasm32-unknown-unknown`, drawn by `taco-platform-web` (canvas on WebGPU, with WebGL2 as
the fallback the browsers of the tests used; pointer, touch and wheel; a hidden `<textarea>` for
keyboard and IME composition; clipboard events; the ARIA mirror of the accessibility tree), a client of a
session on a node. The transport is iroh itself: iroh 1.5 builds for the browser (QUIC inside a
WebSocket to a relay), so the page uses the same signed services as every device and no WebSocket
bridge was written. It needs a clang for wasm32 at build time (ring). The browser is a device of the
group: pairing by code over `taco/pair/1` (`--web-pair-secs` on the node writes `pair.code`; a link with
`?code=` pairs without typing), the device key in `localStorage`. The node serves the session's tree
(`taco/workspace/1`: `Info`, `Snapshot`, `Write`), runs rust-analyzer in that same directory
(`taco/lsp/1`, from phase 7), and serves the bundle (`--web-listen`, `--web-assets`). The page keeps
the tree in memory (`MirrorWorkspace`), because `Workspace` is synchronous and a page cannot block, and
writes through in the background. Tested: pure parts natively (key rules, the ARIA mapping, the mirror
workspace against a real `WorkspaceService`, the language server driver against a fake node, the static
server, the node's directory workspace), the whole flow in headless Firefox and Chrome on the Linux laptop
(`browser.feature`, both scenarios, 16 steps each; `scripts/web-smoke.sh`), and by hand on the tablet's
Chrome over the LAN (paired by link, opened a file by touch, typed with `adb input text`, saved; the
file on the node had the text). Screenshots: `docs/img/web-firefox.png`, `web-chrome.png`, `web-tablet.png`.
CI builds the bundle (job `web`).

Left for phase 9: syntax colours in the page (the tree-sitter grammars are C; building them for wasm32 got as far as
a libc subset that ring tolerates and stopped at the `tree-sitter-css` build script, see `docs/web.md`), tasks on the node from the page (`cargo test` and the output panel), the hover,
completion and definition requests of the language server (the `Session` has them; the other agent's
work on `LspClient` is where the widgets come from), refreshing the copy of the tree when the node's files
change, lazy loading for projects larger than the snapshot limits, `navigator.clipboard.readText` for
the paste command, moving DOM focus to the mirrored element of the focused node, and the manual
screen reader test of phase 10. A browser job on the Linux laptop nightly, with Xvfb for Firefox.

## Phase 10: alpha (M)

- Manual accessibility tests before the release: NVDA and Narrator on Windows, TalkBack on
  the tablet, NVDA with Firefox and Chrome, ideally with a daily screen reader user.
- Packages: a Windows zip or installer, a signed APK, the web build on a static host.
- A security review of signatures, encryption, revocation and the policy filter.
- Two weeks of daily use (alpha criterion 1), with every lost-work or wrong-state incident
  fixed before the release.

Update 2026-12-02 (branch `night/release-feed`): the package side of phase 10 is a release workflow and a signed feed (`docs/release.md`). `.github/workflows/release.yml` publishes the stable channel on a `v*` tag and the preview channel every night from `develop` (and on `workflow_dispatch`): `taco-editor` and `taco-node` as `.zip` (Windows) and `.tar.zst` (Linux) with the licence files, `taco-android` as an APK signed with a release keystore, and `stable.json` or `preview.json` with an Ed25519 signature in the fixed release `feed`. `tools/taco-feed` writes, signs and verifies the feed; the public key is `keys/release.pub`, the private key and the keystore are Actions secrets with offline copies. Not done: the web build on a static host, a Windows installer (the taco-installer repository does that), packages that are not built here (rust-analyzer, Node.js, agents), the version in the binaries (`0.0.0` still), the nightly schedule until `develop` reaches `main`.

Update 2026-12-01 (branch `night/a11y`): criterion 6 is ready for the listening, and criterion 1 has its checklist.
What the machine checks, with the evidence in `docs/a11y-check/`, is in `docs/accessibility.md`; the two weeks are
`docs/alpha-checklist.md`.

- The text area is a text run per line with the caret as a selection over them (it was the caret's line as the value), with
  word starts, long lines in linked runs, `SetTextSelection` and `Click` from the reader, the diagnostic at the caret in the
  description and in a live region, and no line numbers in the text. The completion list is a list box whose active option is
  the platform's focus and whose options take the click action.
- The status bar no longer talks when the caret moves: the position is a plain group, the messages (session, agents, the editor's
  last message) are one polite live region. UI Automation raises its live region event on a change of the name, not of the value,
  so a live region carries its text in its name (the live regions of the task and test status had the text in the value and were
  never announced on Windows; found by catching `LiveRegionChanged` with the COM client in the VM).
- F6 and Shift+F6 between regions, a panel takes the focus when it opens and gives it back (closing it, Escape), popups are
  modal dialogs, every focused element has a ring. The editor on the desktop writes `%APPDATA%\Taco\taco.log` (it had no log).
- Windows VM: 51 UI Automation checks true (text pattern, moves, Select, live region events, active option as focus, Invoke), and a
  portable NVDA 2026.3.1 with the silent synthesizer read the four actions: its log is the evidence. Tablet: `uiautomator` checks
  and the 11 scenarios pass on the Galaxy Tab A9+. Browser: the mirror pages read by Chromium.
- Update 2026-12-02: NVDA no longer says "line feed" at the end of a line (an invisible char stands before the break of each line with
  text; the log shows the char instead of the name), and on Android the text area exposes the caret line and three on each side, which
  is what TalkBack reads on focus. 52 UI Automation checks and 15 `uiautomator` checks pass; `ReaderProfile` in `taco-ui` is set by the host.
- Not done: the listening itself (NVDA with a person, TalkBack speech), Narrator, NVDA with Firefox and Chrome, the font scale of
  Android, a setting for the politeness of live regions, a caret that the browser mirror follows. `docs/accessibility.md` lists the gaps.

Check: all seven alpha criteria.

## Phase 11: modules (L, after alpha)

A plan agreed with the owner on 2026-12-02; of it only the `.taco` file format exists (`crates/taco-module`,
not used by the editor yet). Taco gets no plugin API in the
VS Code sense. An extension is a module like the ones Taco is already built from, and the editor and
its UI are modules too. The phase turns the crates that `taco-app` wires by hand today into modules
behind one contract, then lets modules come from outside the repository as `.taco` files.

What exists: the node, sessions, agents, tasks, the test explorer, LSP and the languages are separate
crates (`taco-node`, `taco-session`, `taco-agents`, `taco-exec`, `taco-app::tasks`, `taco-app::lsp`,
Rustaco's syntax packs), each wired into `taco-app` or `apps/taco-node` by code. Rustaco's browser build
already loads each language as its own WASM pack on first use.

- **The module contract.** A module declares what it provides (commands, panels, a language, a service
  on the node such as `taco/agents/1`), what it needs from other modules, where it runs (the editor,
  a node, the browser), and its permissions (project files read or written, programs it may start,
  network: none, the LAN, or named hosts). Built-in modules use the same contract as outside ones;
  the editor, the panels and the node's services are registered through it instead of being wired in
  `taco-app` by hand.
- **The editor and its UI as modules.** The text area, the panels (files, tasks, tests, agents, diff,
  terminal) and the status bar register into fixed places of the shell. A module has no free-form UI
  of its own: it contributes to the command palette, a panel built from `taco-ui` widgets, diagnostics,
  hover, completion and the status bar's live region, so the design system and accessibility hold for
  every module.
- **The `.taco` file.** One format for every module that comes from outside: a zip with
  `module.toml` (name, version, licence, kind, where it runs, permissions), its payload and a
  signature. A language pack carries `grammar.wasm` (a tree-sitter grammar built with
  `tree-sitter build --wasm`), `queries/*.scm` (highlights, folds, locals, injections) and the
  editing rules (extensions, comments, brackets, auto-closing, indentation); it is data and runs no
  code of its own. A module with code carries `module.wasm`, a WebAssembly component that sees only
  the host functions its permissions allow. A bare `.wasm` file is not accepted: without
  `module.toml` there is no name and no permission list.
- **One engine for the outside modules.** wasmtime (Apache-2.0 with the LLVM exception) runs
  `module.wasm` on Windows and Android, and loads `grammar.wasm` through tree-sitter's WASM support,
  as Zed does. The browser runs both natively. Languages built into Taco (Rust, TOML, Markdown and the
  rest of Rustaco's catalog) stay compiled in.
- **Where code runs.** A module with code runs on a node by default, next to the project, as
  rust-analyzer does for the tablet today, and the editor gets its results through the node's services.
  The same module then works on the tablet and in the browser without running there.
- **Distribution.** A module installed on one device is added to the device group's settings and
  signed like the device list, so the group's other devices fetch it from a node. A module may also
  come from a git repository pinned to a commit. There is no central marketplace.
- **The modules panel.** One list of every module, built-in and added: name, version, source
  (built-in, a file, a repository and commit), where it runs, its permissions, licence and state
  (running, off, failed with the reason). Add a `.taco` file: the panel shows the declared
  permissions before anything is installed. Turn a module off or remove it without a restart where
  the module allows it. Keyboard and screen readers as for the other panels.

First modules to port as the check of the contract: WGSL and PHL as `.taco` language packs (both are
compiled into Rustaco 1.1.0 today), and one module with code that runs on a node.

Check: a Gherkin feature `modules.feature`. Scenarios:
- the panel lists the built-in modules;
- a `.taco` language pack added on the desktop highlights its files on the desktop, on the tablet and
  in the browser without a rebuild;
- a module with code asks for exactly the permissions in its `module.toml`, and is refused a file
  outside them;
- turning a module off removes its commands and panel contributions;
- a `.taco` file with a broken signature or without `module.toml` is refused with the reason.

## Phase 12: Taco's own agent (M to L, after alpha)

Kilo was replaced by taco-agent on 2026-12-03; the installer and the feed carry no Node.js.

Decision D7, 2026-12-03. The agent that Taco hosts for local models is written in Rust and lives in this
repository, so a node needs one binary and no Node.js. `docs/agents.md` has the configuration.

**Process.** `taco-agent` (`crates/taco-agent`, a library and a binary) speaks ACP version 1 on stdin and
stdout, the agent side of what `taco-agents` does as a client. It is listed in `[agents.kinds.taco]` of
`machine.toml` and started by the node in the agent's worktree on `agent/<name>`, like Claude Code or Kilo. It
reuses the JSON-RPC line decoder of `taco-agents`. It uses neither the client's file system nor its terminal
methods (Taco offers none), so it reads and writes the worktree itself, and writes only what the client allowed.

**Model.** The endpoint, the model name and the optional key come from the kind in `machine.toml`: `args`
(`--endpoint`, `--model`, `--provider`, `--context-tokens`) and `env` (the key, in `TACO_AGENT_KEY` or
`ANTHROPIC_API_KEY`). The key is read from the environment, sent only to the endpoint, never written to a log,
a message to the client or the environment of a command it runs. Two providers sit behind one trait
(`Provider`): `openai`, for `POST <endpoint>/chat/completions` with `stream: true` and `tools`, and
`anthropic`, for `POST <endpoint>/messages` with `tool_use` and `tool_result` blocks. The HTTP client has no
proxy and contacts nothing but the endpoint.

**Loop.** One prompt is a turn. The turn sends the history to the model and streams the answer to the client as
message chunks (thinking text as thought chunks). When the answer asks for tools, each call is announced
(`tool_call`), run and answered (`tool_call_update`), the results go back to the model, and the loop repeats until
an answer has no calls (`end_turn`), 40 requests have been made (`max_turn_requests`, `--max-steps`) or the
client sent `session/cancel` (`cancelled`). A cancel ends the wait for the model within 50 ms, closes the
connection so that the server stops generating, answers a question that waits with "cancelled" and kills a
running command with its process tree. Token counts come from the server (`usage`) and are reported as ACP usage.

**Context budget.** The window is set with `--context-tokens` (32768 unless told). Before each request the
history is cut to three quarters of it: first the output of the oldest tool calls is replaced by one line with
its length and its first 100 characters, then, if that is not enough, the oldest steps are left out and the
first user message says so. The newest six entries and the task are never touched. No summary is requested from
the model; that would cost a request and a model that is not good at it would lose facts.

**Tools.** `read_file` (numbered lines, 2000 lines or 60,000 characters at most, then `offset`), `list_dir`,
`search_text` (ripgrep's `grep-regex` and `grep-searcher` over `ignore`'s walker, so `.gitignore` applies; 100
matches at most), `edit_file` (replace an exact string, once or everywhere; a file with Windows line ends is
matched with the model's `\n` turned into `\r\n`), `create_file`, `run_command` (`sh -c`, `cmd /C` on Windows,
in the worktree, 120 s at most, output cut to its first 4 KB and last 8 KB). No tool fetches a URL or opens a
socket; the only network traffic is the request to the model endpoint. A command the user allows can of course
use the network, as in any agent.

**Approvals.** The agent asks with `session/request_permission` and always offers "Allow once" and "Reject".
`edit_file` and `create_file` send kind `edit` with the whole old and new file as ACP `diff` content (the replaced
and the new snippet above 200,000 characters), so the approvals panel shows the proposal and the review shows the
result. `run_command` sends kind `execute`. A read outside the worktree, or of a file that is secret by name
(`.env*`, `*.pem`, `*.key`, `id_rsa*`), sends kind `read`, and the project's automatic policy never allows
a path outside the worktree. Reading, listing and searching inside the worktree ask nothing, as for Claude Code
and Kilo; they are announced as tool calls. Writing outside the worktree or into `.git` is refused without asking.
What may happen without a question is the project's `[agents]` policy in `.taco/policy.toml`, evaluated by the
node before a request reaches a person; the agent has no setting of its own that allows more. A client that
cannot be asked is treated as a refusal. The review before the merge applies as for every agent.

**Model features.** The agent needs tool calling. A server that answers a request with tools with HTTP 400 or
422 that mentions tools (vLLM without `--enable-auto-tool-choice`, an Ollama model without tool support) gets one
more request without tools; the session then continues as a chat, the system prompt says that the agent
cannot read or change anything, and the client sees a message that says so once. A model that writes its call as
`<tool_call>{...}</tool_call>` text (the Hermes format of Qwen models) has the call read from the text. Streaming
is expected; a server that ignores `stream: true` and answers with one JSON object is read as well. `--no-thinking`
passes `chat_template_kwargs.enable_thinking = false` for models that think first.

**Left out on purpose in the first slice:** the terminal methods of ACP (`terminal/create` and the rest: Taco
offers none yet; when it does, `run_command` uses them so that the output reaches the tasks view and the
bidding), the file system methods, session loading (`session/load`), images, MCP servers, a summary of old
context by the model, extended thinking and prompt caching of the Anthropic provider, a second tool-call format
besides the structured one and the Hermes text format.

State on 2026-12-03 (branch `night/taco-agent`):

- `crates/taco-agent`: configuration, the two providers, the six tools, the context budget, the loop, ACP on a
  pair of streams, and `fake_server`, a scripted model server for both wire formats that the tests use.
- Tests: unit tests (configuration, the stream decoders of both providers, the request bodies, tools on a
  temporary folder, the context budget, the text-call parser) and `tests/acp.rs`, which runs the binary on pipes
  against the scripted server: text answer, read without a question, edit with its diff, rejection, command,
  cancel during the stream (the server sees the hang-up), cancel while a question waits, cancel of a running
  command, the key reaches the endpoint and nothing else, a server without tools, the step limit, the context
  budget, `AGENTS.md`, both providers.
- `tests/features/agent_taco.feature` (tags `@headless @multi-device @agents @agents-taco`, in CI): a session started
  from the panel, a command that waits for approval on the tablet, an edit that lands in the worktree only after
  approval, the review in the diff view and its acceptance, a cancelled run.
- Real model (vLLM on a machine of the home network, model id `qwen`, Qwen3.8-Flash-Next, through an ssh port forward
  because the Linux laptop did not reach the port). On the Linux laptop, with a headless node and the probe as the second device:
  the model read the file, proposed one edit, the request arrived with its diff, Allow once wrote it, the review and
  the accept merged it (5.9 s from the start to the request, 10.6 s to idle); a command waited for approval, ran after
  Allow once and was not run after Reject; a cancel in the middle of a long answer ended the turn in under a second.
  `tests/features/agent_devices_taco.feature` (`@agents-device-taco`, `AGENT=taco scripts/agents-devices.sh windows`)
  passed in the Windows 11 VM: 20 steps, from the request to the merge. Logs and screenshots are in
  `docs/agents-check/taco/`. The model called the tools correctly in these runs; they are a handful of runs, not a
  measure of the model.
State on 2026-12-03 (branch `night/agent-package`, second slice): `taco-agent` is a package of the release feed (`taco-agent-<version>-<target>`,
  zip on Windows and tar.zst on Linux, in the workload `agents`; `docs/release.md`), and `object-pl/taco-installer` has the default entry for it:
  `[agents.kinds.taco]` in both `machine.toml` files, with the provider, the endpoint, the model and the context size asked in the
  window and on the command line and an optional key stored only in the entry's `env`. It was installed from the preview feed on
  the Linux laptop and in the Windows VM and pointed at the real model. On the tablet (Galaxy Tab, APK of the preview feed) a session was
  started in the Taco app, the edit request was answered there (12.9 s from the start to the request, 6.0 s from Allow once to idle)
  and the diff was reviewed and accepted there (`docs/agents-check/taco/`). Not done: the Anthropic provider against the real
  service (no key); the feature `agent_devices_taco.feature` on the tablet (it needs the automation endpoint, which the release APK
  lacks); a longer trial of the agent with a larger task. Kilo was replaced by taco-agent on 2026-12-03; the installer and the feed carry no Node.js (`agent-kilo` and `node-runtime` are gone from the feed).

Check: `agent_taco.feature` in CI, and `agent_devices_taco.feature` in the Windows VM with the real model (passed), plus the
same flow on the tablet by hand (passed, see the state above). With that, Kilo CLI and `node-runtime` left the installer's agent workload on 2026-12-03: Kilo was replaced by taco-agent; the installer and the feed carry no Node.js.

## Phase 13: waking a device in the background (M, after alpha)

A plan agreed with the owner on 2026-12-05; nothing of it is implemented. On Android the node closes its
whole iroh endpoint after 30 s in the background, relay link included, so no other device can reach the
tablet until it is opened again. This phase adds a Wake button next to such a device in the Group panel.

- **Firebase Cloud Messaging is the default way.** It works on every Android device with Google Play
  without a second app, and it is the one path that Xiaomi, Samsung and Huawei let through when they put
  background apps to sleep. The message carries no content, only "wake up"; the work itself then goes over
  iroh as today. Firebase also covers iOS through APNs later.
- **UnifiedPush is the fallback** for devices without Google (GrapheneOS and similar) and for customers who
  do not want Google. It needs a distributor app on the device and an ntfy server; the company one would run
  on the company VPS.
- **"Keep reachable in background"** is a setting for those who prefer the old behaviour: the endpoint and
  the relay link stay open (a relay ping every 15 s) and Wake always works, at a cost in battery.
- **One wake interface in the code**, with FCM, UnifiedPush and "none" behind it. On wake the app reopens
  the endpoint with the same device key, sends Hello and announces itself; the Group panel of the device that
  pressed Wake shows connecting until then.

Before any code: a Firebase project on the company account (the owner creates it or gives access), and a
small sender service holding the Firebase key, most likely next to `taco-relay` on the company VPS. Both are
production changes and wait for the owner's consent.

Check: the tablet in the background for 10 minutes with its endpoint closed; Wake on the laptop brings it to
online within a few seconds, through FCM on the Galaxy Tab and the Xiaomi and through UnifiedPush on a device
without Google.

## Linux desktop (S, after alpha)

The desktop platform crate (`taco-platform-desktop`) and the winit host are shared by Windows and Linux; the Linux editor is the same program with the Windows-only pieces behind `cfg(windows)`. The ROADMAP's "Linux with a UI" is therefore no longer a separate port. State on 2026-12-05, checked on a GNOME 50 Wayland laptop:

- Done: File: Open folder... through the XDG desktop portal (`rfd`, no GTK) with the editor's own folder browser when there is no portal; the title bar and the window buttons drawn by the application on Wayland and X11 (maximize, minimize, edge resizing); `file://` arguments for "Open with"; the terminal on `$SHELL`; the clipboard (data-control on wlroots and KDE, Xwayland on GNOME); the settings in `$XDG_CONFIG_HOME/taco`; the editor starting the node (`taco-node` or `taco-tray`) and talking to it over `127.0.0.1` with `ipc.json` (mode 0600).
- Not done: the folder dialog as a child of the editor window; IME checked with a real input method; reveal in the file manager (the editor has no such command yet); fractional scaling and mixed-DPI monitors checked on hardware (winit reports the scale; only 100% was seen); a Wayland-only session without a clipboard protocol (GNOME without Xwayland) has no clipboard; the desktop file and the installer are the packaging work (`docs/release.md`).

## Testing (cross-cutting)

The strategy is in `docs/testing.md`. Levels: unit, integration (real git, real iroh on loopback),
UI on the accessibility tree, visual (a few offscreen renders against reference images), acceptance
in Gherkin, device runs and agent runs.

What exists on 2026-12-01 (branch `night/testing`):

- Unit, integration and UI tests per crate, as before.
- `taco-acceptance` (`tests/acceptance`, features in `tests/features/`): the `cucumber` runner
  (MIT OR Apache-2.0, default features off, no licence added) over a `Driver` port with two
  adapters, in-process headless and remote through the automation endpoint. Features for editing
  basics, the command palette, find in files, the terminal and external file changes run on both
  adapters in CI; one `@pending` feature per alpha criterion that cannot run yet.
- `taco-automation`: the opt-in endpoint (cargo feature `automation` of `apps/taco`, environment
  variable `TACO_AUTOMATION`, loopback only, a token on every request), a client, and the `taco-mcp`
  server that lets an agent drive a running Taco.

What each phase adds: a phase counts as done only when the acceptance feature of its alpha
criterion is executable, with its `@pending` tag removed, on the drivers named in the file.

| Criterion | Feature file | Turned on by |
|-----------|--------------|--------------|
| 1. Daily editing | `editing_basics`, `command_palette`, `find_in_files`, `terminal`, `external_change`, `completion`, `hover_and_definitions`, `problems`, `diff_view` | phase 4 (running) |
| 2. Session handover | `session_handover` (`@multi-device`: two app instances) | phase 6 UI for "wait or take" |
| 3. `cargo test` on a node | `remote_cargo_test` | phases 4b and 7 |
| 4. Agent approvals and review | `agent_approvals` (`@agents`, nodes of the test process), `agent_devices` and `agent_devices_kilo` (by hand on the tablet and the VM) | phase 8 (running) |
| 5. Browser | `browser` (`@browser`, `TACO_DRIVER=browser`) | phase 9 (running on the Linux laptop in Firefox and Chrome) |
| 6. Screen readers | `screen_readers` (11 scenarios on the tree and the reader's moves, headless, loopback, Windows VM, tablet; one `@manual` scenario for the listening) | phase 10 (machine part running; the listening is the user's, `docs/accessibility.md`) |
| 7. No data loss | `external_change` now, `no_data_loss` | phase 6 |

Open items for the test setup itself: a second driver instance for `@multi-device` scenarios, the
visual tests with reference images, a nightly job on the Linux laptop that runs the suite against the
tablet and the Windows VM and keeps the report, and a checklist file for agent runs.

## Order and parallel work

```
0 → 1 → 2 → 3 → 4 → 4b ────────→ 10
              └→ 5 → 6 → 7 → 8 ──┘
                           └→ 9 ─┘
```

Phases 11 (modules) and 12 (Taco's own agent) come after the alpha.

Phase 5 needs nothing from the UI and can start after phase 1 with a second person; phases
6 and 7 then run alongside 3 and 4. With two people the alpha is about six to eight months
away.

## Risks

- **Pushing from Android.** Settled on 2026-11-30 (`docs/push-spike.md`): gix 0.91 has no
  push, and `HttpStore` in `taco-session` does the atomic conditional push over smart HTTP
  without a git binary. It passed against a local `git http-backend` and GitHub, and ran on
  the tablet. What remains for phase 6: a token for the session repository in the platform's
  keystore, SSH remotes (no SSH client on the tablet), and Forgejo with the new adapter.
- **The soft keyboard after caret moves.** The spike types correctly only while the caret
  stays where the keyboard last typed; the fix needs the IME model from phase 1 and may
  differ between keyboards (Samsung, Gboard).
- **AccessKit on Android** is younger than its Windows adapter; TalkBack support may need
  work upstream.
- **iroh relays for the browser.** Every browser session goes through a relay; the public
  relays' limits under steady use are unknown, so an own relay may be needed already in
  alpha. A relay is one binary (`iroh-relay`, `--dev` for plain HTTP on a LAN) and the node takes `--relay URL`, which the
  pairing code carries to the page, so the own relay works today; what stays unknown is the public ones'
  limits.
- **Scope.** Taco is an editor, a distributed scheduler, a sync engine and an agent host at
  once. The phase checks are there to stop the next phase from starting on a foundation
  that does not hold.

Update 2026-12-04 (branch `one-node`): one node and one group per desktop device. The tray process is the node; the editor does not host one on a desktop (Android keeps its in-process node). The tray serves the connectors of the node on a loopback port with a secret per start in `ipc.json` of the group folder (`apps/taco-node/src/ipc.rs`); the editor probes it, starts `taco-tray` when it is absent (`start.rs`: `TACO_TRAY_EXE`, a sibling program, the installer's `state.json`, the start-at-login value), waits up to five seconds, starts it again when it goes away (at most once in 15 s), and runs without a group, with a note in the status bar and the Group panel, when the node package is not installed. The editor's identity folder is the node's group folder: pairing and joining write there, the node takes `group.state` over from disk, the tray starts the node when a group appears, and the tray menu has "Pair a device" and "Join a group" (code from the clipboard). A group in the old `identity/` moves to `node/` (`taco-pair`, `migrate.rs`); two different groups keep the node's and leave `identity/` alone. Checked in the Windows VM (`scripts/windows-vm-one-node.sh`, `docs/screenshots/one-node-vm-group-panel.png`): with no tray running the editor started `taco-tray.exe` next to it, one tray process ran, its node started and the Group panel listed the device. Left: a tray that the owner quits from its menu is started again by a running editor; no QR code in the tray box.

Update 2026-12-04 (branch `claude/android-parity`): Android brought to the state of the desktop. The pull request CI builds the Taco APK (job `android`, artifact `taco-apk`; it found two warnings that `-D warnings` would have failed on). Checked feature by feature on the Galaxy Tab A9+ with a build of the day (`docs/android-check/log.md`, screenshots there): start, folders, tree, tabs, editing with Gboard, auto save, the dock, several Editor panels, the View menu with submenus, themes, the Group panel, pairing with a group made on the Linux laptop, tasks on a node, the shell on a node, portrait. Fixed: no way to open a folder (the editor now browses folders itself on a platform without a dialog), the empty Terminal panel did not offer the shell on another device, the tablet's node started only at the next launch after pairing (it starts within a second now), the language server asked a group that did not exist yet (it retries quietly), the app always opened its default folder instead of the one opened last, and a drag on a splitter or a panel header scrolled instead of moving it (fixed in the kit as `Element::touch_drag`, object-kit-apps 0.3.1). Left: TalkBack by ear, a way to give the app access to all of shared storage, finding the other devices without `peers.txt`, a relay or a session remote, and the glyph font of the remote shell's prompt.
