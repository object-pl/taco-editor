# Testing

This file is the test strategy of Taco: which levels exist, where their tests live, what runs
on every pull request and what runs on devices, how acceptance scenarios are written in
Gherkin, and how an agent drives a running editor. The test explorer for the user's own
projects (part B) is a roadmap phase, see `ROADMAP.md`, phase 4b.

## Levels

| Level | Lives in | Checks | Runs |
|-------|----------|--------|------|
| Unit | `#[cfg(test)]` in each crate | one type or function, no I/O or a temporary folder | every PR |
| Integration | `tests/` of a crate | several modules with real git (`git http-backend`), real iroh endpoints on loopback, real PTY and file watcher | every PR |
| UI | `crates/taco-app/tests/ui.rs`, `crates/taco-app/tests/phone.rs`, `apps/gallery/tests` | the application on synthetic events, asserted on the AccessKit tree (`A11yTree`); no window, no GPU, deterministic | every PR |
| Visual | `tests/visual/` (planned, see below) | an offscreen render of a few key screens against a reference image with a tolerance | every PR, where a GPU or a software rasterizer exists |
| Acceptance | `tests/features/*.feature`, steps in `tests/acceptance` | one feature per alpha criterion and per key flow, in Gherkin, through the Driver port | headless on every PR, device drivers on demand and nightly |
| Device runs | `scripts/windows-vm-*.sh`, `scripts/android-push.sh`, the acceptance suite with the remote driver | the real window, UI Automation, the tablet | manual or nightly on the Linux laptop, with a report and screenshots |
| Agent runs | an agent (Claude Code) on the MCP server `taco-mcp` | exploratory checks and written checklists on a real app | on demand |

A level answers one kind of question. A parser bug is a unit test. A handover that needs a git
server and two keys is an integration test. A tab that must be selected after Ctrl+PageUp is a
UI test or an acceptance scenario. Only the acceptance level names the alpha criteria.

Rules for every level:

- Fake data only. Names, paths and texts in tests are invented (`demo`, `notes.md`,
  `# Theirs`); no client names, no real hostnames or tokens.
- No test depends on the user's configuration: settings come from a temporary folder, the
  shell of the terminal is set in the project settings.
- Integration tests start their own servers on loopback ports chosen by the system.
- A test that needs the network beyond loopback, a GPU or a device says so in its tags or its
  name, and is skipped, not failed, where the thing is missing.

## Acceptance scenarios

Scenarios are Gherkin in English, in `tests/features/`. Each alpha criterion has a feature
file; criteria whose phase has not landed have `@pending` scenarios that are listed and
skipped, so the file exists from the start and the phase turns it on.

The runner is the `cucumber` crate (MIT OR Apache-2.0, 0.23). Its default feature `macros`
pulls in `synthez`, which is Blue Oak Model License 1.0.0 and not in `deny.toml`, so the crate
is used with default features off and the steps are registered with the plain API
(`tests/acceptance/src/steps.rs`). No licence was added.

### The Driver port

Steps know one trait, `Driver` (`tests/acceptance/src/driver.rs`): tree, act (click, focus or the accessibility action `activate` on a
node by role and label), traverse (one move of a screen reader through the focused text field, see below), key, text, screenshot, wait. Two adapters implement it.

| Adapter | What it drives | Used for |
|---------|----------------|----------|
| `HeadlessDriver` | `taco-app` in the test process on the platform services of the machine (real file watcher and PTY), no window, no GPU | CI, local runs |
| `RemoteDriver` | any running Taco with the automation endpoint on, over TCP | a window on Windows, the Windows VM, the tablet through `adb forward` |

`RemoteDriver` also has a loopback mode: the editor runs on a thread of the test process
behind a real endpoint. The whole remote path (socket, token, JSON, settling) is then tested in
CI without a device, with the same feature files.

The adapter is chosen by environment variables:

| Variable | Meaning |
|----------|---------|
| `TACO_DRIVER` | `headless` (default), `loopback`, `remote`, `browser` or `internet` |
| `TACO_REMOTE_ADDR`, `TACO_REMOTE_TOKEN` | the endpoint of the running app (remote) |
| `TACO_PLATFORM` | `windows` (default) or `android`, which scenarios the remote driver runs |
| `TACO_PROJECT_DIR` | the folder the remote app has open, if this machine can write to it; its content is replaced by the demo project |
| `TACO_REPORT_DIR` | screenshots and tree dumps of failed scenarios are written here |
| `TACO_WAIT_SECONDS` | how long a `Then` step polls before it fails (10) |
| `TACO_BROWSER`, `TACO_WEB_NODE`, `TACO_WEB_RELAY`, `TACO_WEB_DIST`, `TACO_WEB_KEEP`, `TACO_CHROMIUM`, `TACO_FIREFOX`, `TACO_BROWSERS` | the browser driver, see "The browser" below |

### Tags

| Tag | Meaning |
|-----|---------|
| `@headless`, `@windows`, `@android`, `@browser`, `@internet` | the drivers or platforms the scenario runs on; loopback runs `@headless` scenarios; `@internet` needs `TACO_DRIVER=internet` and the variables of `scripts/internet-check.sh` (`docs/internet-check/`) |
| `@files` | the scenario writes or reads the project folder; skipped where the driver cannot reach it (the tablet) |
| `@multi-device` | needs two app instances, for example session handover; see "Two devices" below |
| `@agents`, `@agents-taco`, `@agents-device`, `@agents-device-kilo`, `@agents-device-taco` | nodes that host the scripted agent, or Taco's own agent behind a scripted model server, in the test process; a real agent on a real device (by hand); see "Agents on a node" |
| `@pending` | the steps are not defined yet; the scenario is listed and skipped |
| `@unix_host`, `@windows_host` | the scenario checks what the operating system the tests run on does, for example the recovery code file that only Unix writes; skipped on the other system |

A scenario without a tag for the current driver is not run. Feature-level tags apply to all
scenarios of the file.

### Steps

The step table is in the header of `tests/acceptance/src/steps.rs`. Actions are `Given` and
`When` steps (`I open "src/main.rs" from the file tree`, `I type "Hi "`, `I press
"ctrl-shift-p"`, `I click the tab "main.rs"`, `the file "README.md" changes outside the editor
to "..."`). Assertions are `Then` steps (`the tab "main.rs" is shown`, `the multiline text
input "README.md" has the value "..."`, `the status line contains "unsaved"`). Every
assertion polls the tree until it holds or `TACO_WAIT_SECONDS` pass, so a file watcher or a
terminal that answers late does not need a sleep in the scenario, and a failure prints the
whole tree.

### Screen readers in a scenario

`tests/acceptance/src/reader_steps.rs` adds the steps of `screen_readers.feature`: `the screen reader moves to the next
word`, `... selects the previous line`, `... activates the list box option containing "x"`, `the screen reader says "x"`,
`the multiline text input "x" has 4 text runs` or `has the text "..."` or `has the description "..."`, `the caret of ... is at
column 4`, `the selection of ... is 0 to 3`, `I note the live regions` and `no live region has changed since I noted them`, `the live
region contains "x"`, `every node that can be operated has a name`, `the dialog "x" is modal`. A move is not typed keys: `taco_automation::reader`
builds the `accesskit_consumer` tree of the application and does what `accesskit_android::Adapter::traverse_text` does for
characters, words and lines, then sends the `SetTextSelection` request that both the Windows and the Android adapter send. The
tree answer of the endpoint carries what the steps read: the text of a text area (its runs joined), the selection and the column in
it, the description, the live setting, the actions of each node (`click`, `focus`, `set_text_selection`) and whether a dialog is
modal. The `value` of a text area in the answer is the line the caret is on, which is what a reader says when the caret arrives.
`docs/accessibility.md` says what the device scripts add (UI Automation with NVDA's log, `uiautomator`).

### A language server in a scenario

The features that need a server (completion, hover, definitions, references, diagnostics) run
against `taco-fake-lsp`, a scripted server that answers from the words of the open file, so every
answer can be predicted from fake data. `Given the demo project is open with the fake language
server` adds `src/lib.rs` (it calls `answer`, which the server knows) and writes
`[lsp] rust = "taco-fake-lsp:in-process"` into the project settings; the application then starts
the server on a thread of its own process, which needs no program on the device and works on
Android. The setting exists in builds with the cargo feature `fake-lsp` of `taco-app`: the
acceptance crate turns it on, and `apps/taco` turns it on with `automation`, so the builds the
device scripts install have it and no other build does. For a running application the project
has to be seeded before the app starts: `cargo run -p taco-acceptance --example seed -- <folder>
--fake-lsp` (both device scripts do it). The answers of the scripted server are listed in the
header of `crates/taco-fake-lsp/src/lib.rs`.

### The browser

`BrowserDriver` (`tests/acceptance/src/browser.rs`) drives the web build in a headless Firefox or
Chrome. A scenario with `@browser` starts with `Given a node hosts a session of the demo project`,
which starts `iroh-relay --dev` (plain HTTP on a loopback port) and a `taco-node` with
`--web-workspace`, `--web-listen` and `--web-pair-secs`, and `When the session is opened in a browser
through the relay`, which opens the page in the browser, in the test process. The browser automation is the
crate `tests/web-driver` (`taco-web-driver`), written for this and used by nothing that ships. It starts
Chromium (headless, `--remote-debugging-port=0`) and talks Chrome DevTools Protocol over one WebSocket
(`tungstenite`, MIT or Apache-2.0): `Page.navigate`, `Runtime.evaluate`, `Input.dispatchMouseEvent` and
`Input.dispatchKeyEvent`, `Page.captureScreenshot`, `Accessibility.getFullAXTree`, and the console events. Firefox
dropped CDP in version 129, so it is started with `--remote-debugging-port` and driven through WebDriver BiDi
(`browsingContext`, `script.evaluate`, `input.performActions`, `log.entryAdded`) over the same kind of WebSocket;
no geckodriver is needed. The driver answers the Driver port's questions: the tree is the ARIA mirror of the
page (`data-role` is the AccessKit role, `data-bounds` the box in physical pixels, so the steps and the labels
are the ones of every other platform), a click lands in the middle of a node's box, keys and text are typed into
the page as key events of a US keyboard, the screenshot is the browser's. The project folder of the scenario is
the folder the node serves, so `the project file "x" equals "..."` reads what reached the node.

What the run needs: the `taco-node` binary (`TACO_WEB_NODE`), `iroh-relay` (`TACO_WEB_RELAY`, or on the
`PATH`; `cargo install iroh-relay --version 1.5.0 --features server`), the bundle (`TACO_WEB_DIST`,
`scripts/build-web.sh`, default `web/dist`, or the `taco-web` artifact of CI), `rust-analyzer` for the diagnostics
scenario, and a browser. The browser is the one in `TACO_CHROMIUM` or `TACO_FIREFOX`, else the first
`chrome`, `chromium`, `google-chrome` or `firefox` on the `PATH`, else the one `scripts/fetch-browsers.sh`
downloaded into `~/.cache/taco-browsers` (`TACO_BROWSERS`): Chrome for Testing and Firefox, linux x86_64, no npm.
Firefox needs a display, because headless Firefox has no WebGL without one (`Xvfb :97 +extension GLX` and
`DISPLAY=:97` is enough, or the display of a desktop session); Chromium falls back to WebGL2 on SwiftShader and
needs nothing. The browser runs with `--no-sandbox`, since a CI container has no user namespaces for it; it only
opens the bundle served from loopback. Set `TACO_WAIT_SECONDS` to 60 or more: a cold rust-analyzer takes its time.
`TACO_WEB_KEEP=1` keeps the logs of the node and the relay and the project folder after the scenario.
`scripts/web-smoke.sh` does the same flow outside Cucumber (`taco-web-smoke`: pair, open a file, type, wait for a
diagnostic, save, compare the file on the node) and writes screenshots; `scripts/web-session.sh` starts the relay
and the node by hand. `taco-webgl-probe` (`cargo run -p taco-web-driver --bin taco-webgl-probe -- firefox`) says
which settings of a browser on a machine give WebGL2 or WebGPU. What the driver does not do: touch input, and
a second tab or window. The unit tests (`cargo test -p taco-web-driver`) check the chord
notation without a browser.

The browser scenarios are not part of `cargo test --workspace`: they need the things above and are
skipped where `TACO_DRIVER` is not `browser`. They ran on the Linux laptop for this phase (the numbers are in
`ROADMAP.md`); a nightly job there is the place for them.

### Encrypted traffic

`tests/acceptance/src/encrypted.rs` adds the steps of `encrypted_traffic.feature`. It needs no
application window and no external binary: a recording TCP proxy sits in front of the pairing
port, and in front of an iroh relay that runs in the test process on plain http, so the proxy
sees what a relay sees. The two nodes have no IP transport (`clear_ip_transports`), so every
byte they exchange goes through the proxy. A marker string is planted in a device name and in
task output chunks, and the recording must not contain it; a control scenario finds the same
marker in plain text through the same kind of proxy. The scenarios on who may connect use real
`taco-net` nodes on loopback, the remote scenarios open both session store adapters. What each
path uses is in `docs/security.md`. Pairing through a relay uses the same kind of relay in the test
process, and the joining device's `lan=` address is replaced by a closed port, so the only way to
the introducer is the relay.

### Devices of a group

`tests/acceptance/src/group_steps.rs` adds the steps of `group_devices.feature`: three real nodes of
one group (`taco_node_runner::node::Node`) on loopback without a relay, the editor of one of them with
that node's group connector, and the `taco-node` binary (`TACO_NODE_BIN`, else the one beside the test
binaries, built on demand). Whether a node admits a device is checked with a call under that device's
key from an endpoint of the test.

### Two devices

`tests/acceptance/src/multi.rs` adds the steps of `session_handover.feature` and
`no_data_loss.feature`. `Given the desktop and the tablet belong to one group` starts a session
remote (a bare repository behind `git http-backend`, served by the Python wrapper of the
`taco-session` tests on a loopback port), makes one project with a checkout per device, and a
group of two devices (own identity folder and machine settings each). The desktop reaches the
remote through a TCP proxy that a scenario can cut and restore. `I am on the tablet` makes a
device the one the other steps act on and starts its application, so every existing step works
on either device. Both devices are `HeadlessDriver`s, also when `TACO_DRIVER=loopback`. The
scenarios need `git` and `python3` and fail without them. "The app process is killed" forgets the
application without running its destructors: nothing is released or saved, and the next instance
of the same device opens the session from what the remote has.

### Agents on a node

`tests/acceptance/src/agents.rs` adds the steps of `agent_approvals.feature` (tag `@agents`, also
`@multi-device`). `Given an agent runs on a node on the branch "agent/example"` starts two real nodes of
the test process on iroh over loopback (`taco_node_runner::node::Node`): the desktop hosts the scripted ACP
agent of `taco-agents` (`taco-fake-acp-agent`: `TACO_FAKE_ACP_AGENT` names it, otherwise the binary
beside the test binaries, built with the cargo that runs the tests) in a git worktree of a fake crate,
and a tablet-like node of the same group gives the application instance of the tablet its
`AgentsConnector`. No editor window is open on the desktop: it is a node. The agent is prompted through
the same service the panel uses (`edit src/a.rs text`, `run cargo test`), the tablet's application starts
at the first step that needs it and the steps click its buttons (Allow once, Review changes, Accept changes)
and read its tree. A device outside the group is a key that no one enrolled: the node refuses its
signed decision. The scenarios need `git` and no network beyond loopback.

`agent_devices.feature` (`@android @windows @agents-device`) runs a real agent on a real device and is not
part of CI: `scripts/agents-devices.sh` hosts the agent on a headless node and runs it against the tablet
or the Windows VM through the automation endpoint (`-- --tags @agents-device`). `agent_devices_kilo.feature` (`@agents-device-kilo`) is the
same flow with Kilo CLI on a local model (a manual, optional check; the script installs Kilo with npm itself), started with `AGENT=kilo scripts/agents-devices.sh android|windows`; it needs the model on the
home network. `agent_taco.feature` (`@agents-taco`, in CI) is the scenarios of `agent_approvals.feature` with Taco's own agent: `Rig::start_taco` hosts the kind `taco` (`taco-agent`, found like the scripted agent, `TACO_AGENT_BIN` overrides) behind `taco_agent::fake_server`, a model server on a loopback port that answers from a script the steps add to (`the model will answer`, `will run the command`, `will create`, `will go on writing until it is stopped`) and keeps the requests it got, so a step can check what the model was told and whether it saw the connection close after a cancel. `agent_devices_taco.feature` (`@agents-device-taco`) is the same flow with the real model: `AGENT=taco scripts/agents-devices.sh android|windows`.

### Adding a scenario

1. Pick the feature file for the criterion or flow, or add one named after it.
2. Write the scenario with the existing steps; tag the drivers it can run on. Start with
   `Given the demo project is open` (a `Background` does it for the whole file).
3. A missing step is a function in `steps.rs` and one line in `collection()`. A step does one
   thing and goes through the `Driver`; it never reaches into `taco-app`.
4. Run `cargo test -p taco-acceptance` (headless) and `TACO_DRIVER=loopback cargo test -p
   taco-acceptance`. Labels come from the accessibility tree: when a label changes in the UI
   the feature changes in the same pull request.
5. A scenario for a phase that is not done is written with `@pending` and steps that match no
   definition. The phase turns it on by defining the steps and removing the tag.

## The automation endpoint

`crates/taco-automation` lets a test or an agent drive a running Taco through its
accessibility tree.

- Protocol: one JSON object per line over TCP. Every request carries the token:
  `{"token":"...","id":1,"op":"key","keys":"ctrl-s"}`; the answer is
  `{"id":1,"ok":true,"result":{...}}` or `{"id":1,"ok":false,"error":"..."}`.
- Operations: `hello`, `tree` (every node with id, role, label, value, state and bounds),
  `action` (`click` or `focus`, by node (id from the tree) or by role and label), `key`, `text`,
  `screenshot` (PNG, base64), `status` (the status line messages after a sequence number).
- Input goes through the same event path as a window, then the app runs four frames before
  it answers, so the next request sees a settled state.

Security:

- Off by default. The program starts the endpoint only when it was built with the cargo feature
  `automation` (`cargo build -p taco-editor --features automation`) and `TACO_AUTOMATION` is set
  (`TACO_AUTOMATION=127.0.0.1:7878`, port 0 picks one). A release build made without the
  feature contains no endpoint code. Android takes the address from the intent extra
  `automation` and the token from `automation_token`.
- Bound to the loopback interface. An address that is not loopback is refused at startup, and
  the peer address of every connection is checked again.
- Every request carries a token: 128 random bits made at startup, printed to stderr and the
  log as `taco automation: listening on 127.0.0.1:PORT token=...`. `TACO_AUTOMATION_TOKEN` fixes
  the token for a launcher that cannot read stderr (a test setting, never a default). The
  launcher knows such a token already, so it is not printed: the line then ends with
  `token=(from TACO_AUTOMATION_TOKEN)`, also when the token came from the Android intent extra
  `automation_token`. A wrong token gets one error answer and the connection is closed.
- The endpoint can type text and press keys, so it can edit files and run commands in the
  terminal panel with the rights of the user who started Taco. It is a development and test
  tool; it is not shown to users and has no setting in the UI.
- For the tablet the endpoint stays on the tablet's localhost; `adb forward tcp:PORT tcp:PORT`
  makes it reachable from the laptop and nowhere else.

### MCP server for agents

`taco-mcp` (`cargo build -p taco-automation --bin taco-mcp`) is a stdio MCP server with the
same operations as tools: `taco_connect`, `taco_tree`, `taco_click`, `taco_focus`, `taco_key`,
`taco_type`, `taco_status`, `taco_screenshot`. Register it with Claude Code:

```
claude mcp add taco -e TACO_AUTOMATION_ADDR=127.0.0.1:7878 -e TACO_AUTOMATION_TOKEN=<token> -- <path>/taco-mcp
```

Without the two variables the agent calls `taco_connect` with the address and token printed by
the app (printed only when the app made the token; with `TACO_AUTOMATION_TOKEN` it is the value
of that variable). An agent run follows a checklist (a feature file read as text works) or explores; the
findings are filed as issues with the tree and a screenshot attached.

## Visual tests

A few key screens (the shell with a file open, the palette, the high contrast theme) are
rendered offscreen with `Renderer::render_to_image` and compared with reference PNGs in
`tests/visual/`, per channel with a tolerance, and a small share of pixels may differ. A
rasterizer difference between a GPU and the CI software renderer is the reason for the
tolerance. The test skips where no adapter exists. A reference image changes only in a pull
request that says why. Visual tests are few on purpose: the accessibility tree already pins
the structure, and screenshots decide only what the tree cannot.

## Where things run

- Every pull request, CI on Linux and Windows: unit, integration, UI, headless acceptance and
  the loopback run. Time added by acceptance is in the CI notes below.
- Device runs, manual or nightly on the Linux laptop: the acceptance suite with the remote driver
  against the app on the tablet (`adb forward`) and in the Windows VM, plus the scripts in
  `scripts/`. Each run writes a report folder with the console log, a screenshot per scenario
  and the tree of every failed scenario. Tablet access takes `flock ~/tablet.lock`.
- Agent runs: on demand. An agent works through `taco-mcp`, follows a checklist or explores,
  and reports findings with screenshots. An agent run never counts as a pass of a criterion;
  a finding that can be a scenario becomes one.

## Flaky tests

A test that fails once without a code change is a bug in the test or in the code. The order
of handling:

1. The failing run is kept: log, tree dump, screenshot.
2. The cause is a missing wait, a shared resource or a real race. A sleep is not a fix; the
   waits in the steps poll for a condition.
3. While the cause is open the test is tagged `@flaky` (acceptance) or `#[ignore = "flaky:
   <issue>"]` (Rust), with the issue number, and it still runs in a separate non-blocking job
   so it keeps producing evidence.
4. A flaky tag older than two weeks is removed by fixing or by deleting the test.

Retries inside a step are limited to polling for the awaited state. A whole scenario is not
retried to turn red into green.

## Device scripts

Both scripts are for the Linux laptop (they use its adb, its libvirt VM and its Rust targets), take
the device lock where one exists and write a report folder under `target/`.

- `scripts/acceptance-android.sh`: builds the APK with `--features automation`, installs it,
  pushes the demo project (`cargo run -p taco-acceptance --example seed`), starts the app with
  the intent extras `automation` and `automation_token`, runs `adb forward` and the suite with
  `TACO_DRIVER=remote TACO_PLATFORM=android`. `@files` and desktop-only scenarios are skipped.
- `scripts/acceptance-windows-vm.sh`: cross-builds `taco.exe` with `--features automation`
  (cargo xwin), copies exe and demo project into the VM, starts the app in the interactive
  session with the endpoint on the VM's localhost, forwards that port over the ssh connection
  to the VM and runs the suite with `TACO_DRIVER=remote TACO_PLATFORM=windows`.

A window on a Windows desktop works the same way: start `taco.exe` built with the feature, set
`TACO_AUTOMATION` (and `TACO_PROJECT_DIR` for the folder it opened, which enables `@files`).

## Findings of the first device runs (2026-12-01)

- Windows VM: 12 scenarios, 90 steps pass (the `@files` ones are skipped because the project
  folder is inside the VM; the terminal scenario runs on ConPTY with `cmd.exe`).
- Tablet (Galaxy Tab A9+, Android 16): 11 scenarios, 82 steps pass. The terminal and `@files`
  scenarios are not part of the Android set.
- The suite found that on the tablet a fresh start has no focused element, and chords such as
  Ctrl+Shift+P do nothing until a click or a focus action puts focus somewhere; the same chord
  works at once in the headless run. The driver focuses the file tree when it resets the
  application. Whether a hardware keyboard on the tablet is affected the same way is not
  checked yet.
- Search keeps its query between uses; a scenario that types into it clears it first.
- The Android manifest gets `android.permission.INTERNET`, which a loopback socket needs (and
  sessions will).

## Findings of the editor feature runs (2026-12-01, branch `night/editor-work`)

- Headless and loopback: 32 scenarios, 316 steps pass (14 scenarios added for completion, hover,
  definitions and references, problems and the diff view).
- Windows VM: 25 scenarios, 257 steps pass. The device reset between scenarios had to learn two
  things the new features made visible: a diff tab is a tab that Ctrl+W must close when it is the
  only one left, and the Problems panel stays open between scenarios (a key that toggles it
  would close it), so the reset closes it the way it closes the terminal.
- Tablet (Galaxy Tab A9+, Android 16): 24 scenarios, 249 steps pass, with the scripted language
  server inside the app. The suite found a defect of the soft keyboard glue: when a single-line
  field (the command palette) took the focus from a text area, the keyboard still held the
  text area's text and the field read all of it as typing, so "File: Compare with saved" opened
  with the whole document in the palette. The field now starts with an empty keyboard state and
  ignores reads that still show the old text (`taco-platform-android/src/ime.rs`). A real
  screenshot of the tablet (`adb exec-out screencap`) with Gboard up shows the completion list
  and, in the keyboard's suggestion bar, the word at the caret, so the IME window follows the
  caret while the list is open.
- The reset between scenarios on a long-running application now clicks the Explorer button first
  (an earlier scenario may have left search results in place of the tree), focuses the tree so that chords have a
  place to start, and closes the Problems panel. Closing the last tab puts the focus on the
  explorer; before, the keys had nowhere to go.
- A step defined only for `When` does not match after a `Then` ("And I take a screenshot"):
  cucumber gives an `And` the keyword of the step before it. The screenshot step is defined for
  `Given`, `When` and `Then`.
- Screenshots of the scenarios (`I take a screenshot "name"`) are written into
  `TACO_REPORT_DIR`: the completion list, the hover card, the references panel, an underlined
  diagnostic and the diff in both layouts.

## CI notes

The Linux and Windows jobs run `cargo test --workspace`, which includes the acceptance
harness (`taco-acceptance`, `harness = false`) with the headless driver. The loopback run
is a second invocation of the same test binary with `TACO_DRIVER=loopback`, with nothing to
rebuild. Measured on the Linux laptop (Linux, warm cache): the headless run takes 9 seconds and the
loopback run 8 seconds, 18 scenarios each. The first build adds the `cucumber` dependency
tree (about 40 small crates) and the three new crates to the cached build.

## Accessibility checks on the devices

`scripts/windows-vm-a11y.sh` (UI Automation, optionally NVDA), `scripts/a11y-android.sh` (`uiautomator` after each stage) and
`taco-aria-snapshot` (`tests/web-driver`, the browser mirror in Chromium) check the platform layer for alpha criterion 6; what they prove, how
to run them and where the evidence of the run of 2026-12-01 is (`docs/a11y-check/`) is in `docs/accessibility.md`.

## Findings of the hardening run (2026-12-02, branch `night/hardening`)

- The tasks and test explorer features (`remote_cargo_test`, `test_explorer`) were tagged `@unix` and skipped on
  Windows. Nothing in them needed it: the run on the Windows CI job (60 scenarios, 548 steps, headless and
  loopback, 592 tests of the workspace) passes with the tag gone, `cargo` runs through ConPTY like on Linux, the
  panic location `src\lib.rs:16` is normalised to `src/lib.rs` by `panic_location`, and Ctrl+C ends with the kill
  after the grace period. The tag and its filter in `Profile::runs` are removed. CI also runs on pushes to
  `night/**` branches now.
- Node tests got their UDP ports from `bind(0)`: the port was free only until the test released it, and the
  endpoints of other tests ask the system for ports in the same range ("Failed to bind sockets", seen once on a
  loaded machine and not reproduced since; 24 runs of the `runner` binary, 8 at a time, passed before and after).
  `free_port` (`apps/taco-node/tests/common`, `tests/acceptance/src/ports.rs`) now takes ports from 20000 to 32000,
  below every range a system hands out on its own, and keeps a TCP listener on the same number for the life of the
  process so that a test binary running at the same time cannot take it either.
- The Windows VM runs `cargo test` for a node of the group: `scripts/windows-vm-cargo-test.sh`, evidence in
  `docs/tasks-check/windows-vm/`. Rust in the VM comes from rustup (the VM has internet), the linker is the
  toolchain's `rust-lld` against the Windows SDK and C runtime libraries that cargo-xwin cached on the host.
- The same run started from the tablet: `scripts/windows-vm-cargo-test.sh --tablet`, evidence in
  `docs/tasks-check/windows-vm-tablet/` (four screenshots of the app on the Galaxy Tab, the output of the driver, the
  node log of the VM). The tablet's node cannot reach the NATed VM by itself: the script forwards UDP 2224 of the host
  on all interfaces to the VM (`hostfwd_add hn0 udp::2224-:2224`, QEMU user networking), the tablet's `peers.txt` names
  the VM as `<host LAN address>:2224`, the VM answers the tablet by NAT to the address in its `self.addr`, and the
  snapshot is fetched from a git server on the host by its LAN address (the same URL for the tablet and the VM). No
  relay was needed. The run needed a fix in `taco-exec`: ConPTY ended every row at 200 columns with a line break and
  split the JSON line of a failed test, so the explorer showed `fails_on_purpose` as "not run"; a Windows task now runs
  in a 32000-column terminal.
- The inbox of the agents panel with five requests: `INBOX=1 scripts/agents-devices.sh requests 5` and
  `INBOX=1 scripts/agents-devices.sh windows|android` (example `agents_inbox` of `taco-acceptance`), screenshots
  `docs/screenshots/{vm,tablet}-agents-6-*` and `-7-*`. The headless test `six_requests_in_the_inbox_scroll_and_follow_the_tab_key`
  (`crates/taco-app/tests/ui.rs`) covers the rows, the wheel and Tab.
- nextest: `TACO_EXPLORER_RUNNER=nextest` makes the project of the explorer scenarios use `runner = "nextest"`
  (cargo-nextest 0.9.152 on the PATH, installed with `cargo install cargo-nextest --locked`); the six explorer
  scenarios pass with it, and fail when nextest is missing. nextest names tests `package::binary$test`, which the
  model now turns into the name and group of cargo's runner, and an exact selection becomes `-E 'test(=name)'`.
