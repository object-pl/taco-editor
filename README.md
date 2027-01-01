# Taco

Taco is a code editor written in Rust for Windows, Android and the browser, whose devices share one pool of compute: a session moves between machines in the same state, and builds, tests, language servers and agents run on whichever machine suits them best. The design is in `docs/spec.md` (Polish), the plan to an alpha in `ROADMAP.md`, the review checklist in `docs/review.md` and the test strategy in `docs/testing.md`. This repository is at the start: the crate skeleton and the first spike, which runs on Windows and on an Android tablet.

Text editing comes from [Rustaco](https://crates.io/crates/rustaco-core) (`rustaco-core`, `rustaco-view` 1.x, MIT). Taco uses it as a library.

## Install

Windows: download [TacoSetup.exe](https://github.com/object-pl/taco-installer/releases/latest/download/TacoSetup.exe) and run it. Windows SmartScreen warns once ("More info", "Run anyway") because the program is not code-signed yet. It installs the Taco Installer, which opens a window where the editor workload (the editor and its node) is ticked and installed per user, without administrator rights.

Linux: download [taco-setup](https://github.com/object-pl/taco-installer/releases/latest/download/taco-setup), run `chmod +x taco-setup` and start it. It installs per user, without root, into `~/.local/share/taco`: the launcher "Taco" with its icon in the application menu (`~/.local/share/applications/pl.taco.editor.desktop`, also offered as "Open with Taco" for folders), the commands `taco` and `taco-node` in `~/.local/bin` (a note says when that folder is not on the `PATH`), and the tray, started once after the install and at every login through `~/.config/autostart/taco-tray.desktop`. Removing Taco in the installer deletes exactly these; the settings and the keys of the group stay. The details are in the README of the installer repository.

Both read the signed feed of this repository. Until the first `v*` tag exists there is no stable feed; the nightly preview is `https://github.com/object-pl/taco-installer/releases/download/preview/TacoSetup.exe` and `https://github.com/object-pl/taco-installer/releases/download/preview/taco-setup`. The installer, its command line and the feed are described in `docs/release.md` and in `https://github.com/object-pl/taco-installer`.

## Layout

| Crate | State | Responsibility |
|---|---|---|
| `taco-fs` | implemented | saving a file without leaving half of it (`save`, `save_new`, `is_temporary`): writes and syncs a temporary file in the same folder, keeps symbolic links, permissions and extended attributes, and swaps it into place |
| `taco-platform` | traits | the ports: `Platform` (clipboard, file watcher, PTY, insets, soft keyboard text model), `Window`, `App`, normalized `Event`; `UiShell` drives a `taco-ui` `Ui`; a headless implementation for tests |
| `taco-session` | implemented | `SessionStore` port with two git adapters, snapshots, lease, `Coordinator`, `GroupCrypto` (the real `IdentityCrypto` on `taco-identity`, and a test fake) |
| `taco-node` | implemented | `Workspace` (the remote proxy in `taco-net` is its second implementation), capabilities, bidding and scheduler (Contract Net), "why here", the history of how long a project's tasks took (the cold-cache estimate); `Transport` has an in-process hub and `taco_net::ContractNet` |
| `taco-exec` | implemented | task model (`WorkKind`, `Task` on a snapshot with its source), PTY runner with a handle that interrupts it from another thread, test events, diagnostics, artifacts |
| `taco-render` | shim | re-exports `object_kit_apps::render`: scene of batched primitives, glyph atlas, text through parley, wgpu renderer (window or offscreen) |
| `taco-ui` | shim | re-exports `object-kit-apps` (entities, keymaps and actions along the focus path, taffy layout, widgets, AccessKit tree) and holds the eight themes of Taco |
| `apps/gallery` | app | every widget in an editor-like layout; runs on the platform crates (Windows, Android) |
| `taco-platform-winit` | implemented | winit host shared by Windows, Linux and Android: window, wgpu surface, event conversion, AccessKit adapter, `notify` file watcher |
| `taco-platform-desktop` | implemented | the desktop platform for Windows and Linux: clipboard (arboard), ConPTY or a Unix PTY (through `taco-exec`), the folder dialog (`rfd`), file watching, AccessKit (UI Automation on Windows, AT-SPI on Linux) |
| `taco-platform-android` | implemented | window insets, clipboard and soft keyboard text model over JNI, the camera screen for the pairing code, TalkBack through AccessKit's Android adapter |
| `taco-platform-web` | implemented | the browser host on wasm32: canvas on WebGPU or WebGL2, pointer, touch and wheel, a hidden input for keyboard and IME, clipboard events, the ARIA mirror of the accessibility tree (the mapping is tested natively) |
| `taco-app` | implemented | editor application as a mediator: workspaces, file tree, tabs, command palette, find in files, settings layers, syntax, terminal panel on the platform PTY, file watching with conflicts, LSP client with completion, hover, definitions, references and underlined diagnostics, diff tabs (saved, git) |
| `taco-fake-lsp` | implemented | a scripted language server for tests and device runs, over stdio or inside the process |
| `taco-term` | implemented | terminal model: vte parser into a cell grid with scrollback |
| `apps/taco` | app | the editor on the platform crates (Windows, Linux, Android), `taco [folder...]` |
| `taco-agents` | implemented | ACP version 1 client behind a `Dialect` trait, agent processes in `agent/<name>` worktrees, status model, approvals inbox, the host that runs agents on a node (`AgentHost`), the wire service `taco/agents/1`, the review and acceptance of an agent's branch, `AgentsConnector` |
| `taco-net` | implemented | iroh transport with decorators (compression, reconnection, logging), peer list, pairing, `RemoteWorkspace`, gossip, bidding, live output chunks and cancel requests over iroh (`ContractNet`), language servers on a node (`taco/lsp/1`: the `RemoteLsp` client, path rewriting, framing), `MirrorWorkspace` and `WorkspaceClient` for a client that cannot block, builds for wasm32 |
| `taco-identity` | implemented | device keys, the recovery code and the recovery key derived from it, member lists signed with that key and `Add` entries signed by members, age encryption to the group's devices, pairing, and the QR code (drawing it, and reading it from a camera frame) |
| `taco-pair` | implemented | the group folder on disk (`device.key`, `group.state`, `group.lock`, `group.inbox/`, `group.seen`) and its one writer, pairing on the local network (`PairHost`, `join`) and the move of an old `identity/` folder into the node's folder; used by the editor and by the tray |
| `taco-policy` | implemented | project policy, machine settings and exclusions, the bid filter chain, agent approval rules |
| `taco-module` | implemented, not used yet | the `.taco` module file (roadmap phase 11): manifest with permissions, payload, and an ed25519 signature over both; nothing in the editor opens one yet |
| `apps/taco-node` | app | the node process `taco-node` and the library `taco_node_runner` behind it: answers bids, runs tasks on snapshots in warm worktrees and streams their output, takes the encrypted, signed peer list from `refs/taco/<group>/peers`, keeps session pushes going, runs language servers for other devices; `Node` hosts all of it on a thread with a status (headless binary and tray share it); `ipc` is the local link by which the editor of a desktop reaches the node (loopback, secret in the group folder), `start` finds and starts the node program for the editor |
| `apps/taco-tray` | app | `taco-tray`: the node as a tray process on Windows and Linux (icon, tooltip, menu, start at login, pairing window), the same node headless where there is no notification area. The menu, what each command does and the node's lifecycle are shared (`menu`, `view`, `controller`); `win.rs` and `linux.rs` are the thin backends and `pairkit` is the pairing window drawn with the kit |
| `apps/taco-web` | app | the web build (`wasm32-unknown-unknown`): `taco-app` as a client of a session on a node, pairing by code, the tree mirrored in memory, rust-analyzer from the node; `scripts/build-web.sh` makes the bundle, `docs/web.md` says how it works |
| `spikes/text-area` | spike | winit window, wgpu, Rustaco text area (superseded by `taco-ui`, kept as the reference for the Android setup) |

A crate gets a trait only where the spec plans two implementations. Singletons are not used.

## Running a task on another machine

`taco-node` is the process every machine runs. Two machines in one group (`taco-node init` on the first,
`taco-node device` and `taco-node enroll` for the second, then copy `group.state`; on a desktop with the editor, "Device: Pair a device" and "Device: Join a group" do this instead, see "One node, one group per device") find each other through the signed
peer list in `refs/taco/<group>/peers` on a git remote both can reach (`--peers-remote`), or through `peers.txt`.

A device that pairs needs neither. The grant of the pairing (LAN pairing of `taco-pair`) is followed by introductions: the address of the introducer's node (`self.addr`) and the addresses of the nodes it knows (`peers.txt`, `peers.known`), for members only. The joining device keeps them in `peers.known` of its group directory (same lines as `peers.txt`, lowest priority: the peer list and `peers.txt` win for a device they have), and its node reads the file at start. The node then says hello (`Hello` of `taco/node/1`) to every peer: it sends its address and its signed device list, and gets back the peer's device list and the addresses of the group's nodes the peer knows. So the introducer learns the new device's address, a third node learns that the new device is a member (the device list merges only if its signatures verify, and is saved to `group.state`) and the new device learns the third node from the introducer even when the grant did not name it. An address is only a hint for dialing a device id; membership stays the signed device list, an address sent for another device than the sender is dropped, and a removed or unknown device is never named. The node writes what it knows to `peers.known` as it changes. An introducer or node of an earlier version still pairs and gossips: an old joining device ignores the bytes after the grant, an old node answers the hello with an error and is gossiped to as before. The browser pairing over iroh (`taco-net::join`) is unchanged and sends no introductions.

```
# on the machine that does the work: fetch snapshots of project `demo` from a path valid here
taco-node run --group-dir ~/taco --name builder --peers-remote URL --project-remote demo=/srv/demo.git

# on the machine that asks: run `cargo test` on a commit that is on the remote, or on the
# session's snapshot of the working state (`--snapshot wip`, needs --repo and --session-remote)
taco-node run --group-dir ~/taco --name laptop --peers-remote URL --repo ./demo --project demo 
  --remote URL --snapshot COMMIT --kind test --announce "cargo test -- --nocapture" --exit-when-done
```

The output streams back as it is produced, Ctrl+C on the asking machine cancels the task on the node that runs it, and
the exit code comes back. The node keeps a worktree per project under `<group-dir>/work` and leaves `target/` in it.

The peer list is age ciphertext for the group's devices (the git host does not see addresses), and every node
publishes its own signed record there. Which relay the node uses is `--relay public|none|URL`, or the file `relay` in the
group directory (`docs/relay.md`: how to run a relay of your own); `--paths relay` forbids direct paths. The log says
which path a connection uses (`path to 1a2b3c4d: relay https://...`, later `direct 203.0.113.5:4433`). The token for an
https remote is read from `TACO_SESSION_TOKEN`; the Taco app also reads it from the file named by `session.token_file`
in `machine.toml` (a tablet cannot set variables). The run over the real internet, with a node on a VPS, is in
`docs/internet-check/` (`scripts/internet-check.sh`, `tests/features/internet.feature`, tagged `@internet`).

Both machines print the "why here" record: who offered, who dropped out and why, and how the offers scored.

## The node in the tray (Windows and Linux)

`taco-tray.exe` is the node of decision D3: a process started at login, with no console window in a release build. It
hosts the same node as `taco-node run` and takes the same arguments; without `--group-dir` the group directory is the
`node` folder of the Taco configuration folder (`%APPDATA%\Taco\node`, `TACO_CONFIG_DIR` overrides). While the folder holds no
device, as on a fresh install, the tray shows no message box: it waits with "No group on this device yet" at the top of
the menu. "Create a group on this device" opens a window with the 12 words of the recovery code of the new group and
creates the group only when the person confirms that the words are written down; closing the window creates nothing.
"Pair a device" refuses on a device in no group; "Join a group" enters the code of another device (see "One node, one
group per device"). The tray
starts the node by itself as soon as `group.state` is in its folder, whoever wrote it. A start that fails for another
reason also waits in the menu with the error and the command "Start the node again".

### One node, one group per device

On a desktop the tray process is the node of the device, and the only one. The editor does not host a node on a desktop (the
Android app still does): when it starts and no tray answers, it starts the tray and connects to it.

- **The local link.** The tray opens a TCP port on `127.0.0.1` only (never another address) and writes `ipc.json` in the
  group folder, next to `device.key`, with the port and a secret that is new on every start of the tray (readable by the
  user only on Unix; `%APPDATA%` is private to the user on Windows). A connection that does not open with the secret is closed
  without an answer. Over it the editor reaches what a node gives it: language servers, agents, tasks, the group view,
  shells on other nodes (`apps/taco-node/src/ipc.rs`; the agents use the encoding of `taco-agents`). The editor signs
  its sessions and decisions with the device key it reads from the same folder.
- **Finding and starting the tray.** The editor asks the link first. If nobody answers it starts `taco-tray.exe` and waits
  up to five seconds. Where the program is: `TACO_TRAY_EXE`; a `taco-tray.exe` next to the editor (a build in `target/`);
  the folder of the node package that the installer's `state.json` names (`%LOCALAPPDATA%\Programs\Taco\packages\taco-node\<version>`); the program of
  the start-at-login entry. If none exists the node is not installed: the editor runs without a group and says so in the
  status bar and in the Group panel. If the tray stops later, the editor starts it again within a few seconds, at most once in
  15 seconds. A tray that was quit from its menu is therefore started again by a running editor.
- **One group.** The editor's identity folder is the node's group folder (`%APPDATA%\Taco\node`). "Device: Pair a device"
  creates the group there when there is none, after the window "Recovery code of the new group" has shown the 12 words,
  and a device that joins is enrolled in it. While the node runs it is the one writer of `group.state` (it holds
  `group.lock`); the editor puts the new device into `group.inbox/` and the node adds it within a second. "Device: Join a group" writes the group into this folder, and a device
  that is in a group refuses to join another (it would replace the keys). Nothing is copied by hand.
- **Migration.** A group that an earlier version kept in `identity` moves to `node` at the start of the editor when `node`
  holds none (a key `node` held without a group stays as `device.key.unused`). If both folders hold different groups the
  group of `node` is used, `identity` is left alone, the log has a line and the Group panel a note. Both holding the
  same group needs nothing.


The icon is the Rustaco mark. The tooltip says how many peers are online and how many tasks run; the top of the menu lists
the group, the peers that answered gossip, each running task with its command, how long it has run and why it is here
(a warm worktree of the project, the cores, the power state), the warm projects and the language servers that run for
other devices. Commands:

| Item | What it does |
|---|---|
| Pause accepting tasks | the node declines every announcement, with the owner as the reason in the "why here" of the announcer; tasks already running finish |
| Start at login | writes or removes the entry that starts this program with the arguments it was started with; off by default. Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\TacoNode`. Linux: `~/.config/autostart/taco-tray.desktop` (`$XDG_CONFIG_HOME/autostart`), whose `Exec=` is the path of the running program |
| Pair a device (shows a code) | shows a code in a box and copies it to the clipboard; the code works once for five minutes. A device in no group is told to create one first |
| Join a group (code from the clipboard) | asks once and joins the group of the pairing code that is on the clipboard; refused when this device is in a group |
| Create a group on this device / Start the node again | only while the node is not running; the first shows the recovery code before it creates the group, see above |
| Exclusions | opens `machine.toml` of the group directory in Notepad, on Linux with `xdg-open` (a commented template is created if there is none); restart the tray after editing |
| Open the group folder | opens the group directory in Explorer, on Linux with `xdg-open` |
| Open log | opens `node.log` of the group directory (it rotates to `node.log.1` at 2 MB) |
| Quit | stops the node (the session lease is released, language servers are killed) |

`scripts/windows-vm-tray.sh` builds the tray for Windows, runs it in the test VM, opens its menu for a screenshot and has it bid
for a task announced from the Linux host (see `scripts/windows-vm/README.md`). Only one tray runs per group directory.

The node needs `git` on the `PATH` to fetch the snapshot of a task (on Windows, Git for Windows or MinGit); a node without it answers bids and
then fails the task with "cannot run git".

The tray has no console, so every program the node starts for itself (`git`, version probes, language servers) is started with
`CREATE_NO_WINDOW` (`taco_exec::quiet`). A console of its own, even a hidden one, opens a window when Windows Terminal is the
default terminal, as the check in the test VM showed.

### Linux: the tray, and headless without one

On Linux `taco-tray` shows the same icon and menu as on Windows, as a StatusNotifierItem over D-Bus (the `ksni` crate: no GTK and no libappindicator, so there is no native library to install). KDE, XFCE, Cinnamon and MATE have a host for it. GNOME has none of its own and needs the AppIndicator extension (`gnome-shell-extension-appindicator`, which many distributions ship and enable). When the session has no `org.kde.StatusNotifierWatcher` on the bus, or no session bus at all (a systemd user unit without a login), the program writes one line, `taco-tray: no notification area to show the icon in (...); running the node without a tray`, and runs the node headless exactly like `taco-node run`. The Group panel of the editor is the interface to the node then. Arguments, group folder (`$XDG_CONFIG_HOME/taco/node`, `TACO_CONFIG_DIR` overrides) and the local link of the editor are the same in both cases. One tray runs per group folder (a lock on `tray.lock` in it).

What the menu asks of the desktop. All of it is optional, and each missing piece has a fallback:

| Item | Needs |
|---|---|
| Pair a device | a display (X11 or Wayland) and Vulkan or GL, software rendering included. The window is `apps/taco-tray/src/pairkit.rs`, drawn with the kit, in a process of its own (`taco-tray pair-window --group-dir DIR`). Without one the tray says so and points to the Group panel of the editor |
| Leave this group, Join a group, errors | `zenity` or `kdialog` for the boxes. Without one a desktop notification (`notify-send`) says what was needed, and a question is answered No |
| Join a group | `wl-paste` (wl-clipboard), `xclip` or `xsel`, to read the code from the clipboard |
| Exclusions, Open log, Open the group folder | `xdg-open` |

The pairing window copies the code through the X11 clipboard (`arboard` without its Wayland feature), so under Wayland the session needs XWayland, which most have.

A user unit for a machine without a desktop (`taco-node run` works as well; documented here, installed by nobody):

```
[Unit]
Description=Taco node
After=network-online.target

[Service]
ExecStart=%h/.cargo/bin/taco-node run --group-dir %h/.config/taco/node --name %H --form-factor server
Restart=on-failure
Environment=TACO_SESSION_TOKEN=

[Install]
WantedBy=default.target
```

`systemctl --user enable --now taco-node`, and `loginctl enable-linger $USER` to keep it running without a login. Put the
session token in a file the unit reads (`EnvironmentFile=`) instead of the unit itself.

## Language servers on a node

A device that cannot run a language server (the tablet, later the browser) asks a node to run it. The node starts the
server (`rust-analyzer` or any program the client names) in its warm worktree of the project, on the snapshot the client
is at (the commit of `HEAD` of the client's checkout, fetched like the snapshot of a task), and carries the protocol's byte
stream over the iroh service `taco/lsp/1`. The node rewrites `file://` URIs and root paths in both directions between the
client's workspace root and the worktree (a Windows root and a Linux worktree included), so diagnostics, edits and
locations come back in the client's paths. Files the server reads come from the snapshot; unsaved buffers reach it through
`didOpen` and `didChange` as with a local server.

A server belongs to one device and one project. A client that disconnects and comes back (a restarted editor, a link that
dropped) finds it running: `initialize` is answered from the node's copy, the last diagnostics are sent again, and an
open document the server already has becomes a `didChange`. A server nobody has attached to for two minutes
(`--lsp-linger-secs`) is stopped. The list of programs a client may start is closed: `[lsp] programs = ["rust-analyzer"]` in `machine.toml` and
`--lsp-program NAME` (repeatable) add to it, and with neither only `rust-analyzer` is allowed. A client names a bare program
resolved on the node's `PATH`; a name with a path separator and any argument from the client are refused. A refusal comes back
to the editor as an error and is a line in the node log (`lsp: this node does not run ...`), which the tray's "Open log" shows.

In the editor, `lsp.rust = "node:auto"` lets the group choose by bidding for the work kind `lsp` (the warm worktree weighs
most, a machine that excludes `lsp` or is paused sends no offer), `"node:<name>"` names a node. On a desktop the server
falls back to a local process when no node can be had or this device is the best place; on Android `node:auto` is the
default once the app has a group connection, and the editor starts no local server. The editor reaches the group through an
`LspConnector` (`taco-node`); the implementation over iroh is `Node::lsp_connector()` of `taco_node_runner`. The Android app hosts a
node of its own when its configuration folder has `node/` (`device.key`, `group.state`, `peers.txt`; the same folder as the pairing uses, so pairing the tablet gives it its node at once: the app looks for a group in that folder every second); that node excludes every kind of work, so the tablet only gossips and asks.

Without an editor: `cargo run -p taco-node-runner --example lsp_probe -- --group-dir DIR --root PROJECT --file src/main.rs --node NAME`
joins the group as a tablet-like device, opens the server on the node and prints the diagnostics it publishes.

## Agents on a node

A node can host coding agents. `[agents]` in the node's `machine.toml` lists the repositories agents may work in and the agent
kinds a device may start, by name; a device never sends a program, an argument or a path:

```toml
[agents]
worktrees = "/home/me/agents"          # optional; DIR/work/agents otherwise
[agents.repos]
demo = "/home/me/demo"                 # a checkout; the agent's branch is made from the branch checked out there
[agents.kinds.claude]
program = "node"
args = ["/opt/acp/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"]
```

Each agent is an ACP process in its own git worktree on `agent/<name>`; it runs while no editor window is open, and what it
asks permission for waits in the node's approval inbox. The rules `[agents]` of `.taco/policy.toml` of the repository answer first;
everything else waits for a device of the group, whose decision is signed with its device key and checked against the signed
device list. The node offers the service `taco/agents/1` and adds the label `agents` to its capabilities. In the editor,
`View: Show agents` (`Ctrl+Shift+A`) lists the agents of all nodes, starts one (the node by bidding for the work kind `agent`, or pinned),
shows the requests with Allow once, Reject and the proposed edit, and opens an agent's branch against its base in the diff view; Accept changes
merges it into the branch checked out in the node's repository after a second press, closing the review keeps the branch. A badge in the
top bar counts the requests that wait.

Claude Code runs through `@agentclientprotocol/claude-agent-acp` (Apache-2.0, installed with `npm install --prefix DIR`), which runs the
Claude Code that is signed in on the node; Taco never signs in. The adapter's own auto mode is replaced by the mode in which it asks.
Kilo CLI (MIT) was the second agent the alpha checked, on a local OpenAI-compatible model; it is not in the installer or the feed any more (replaced by taco-agent on 2026-12-03), and `docs/agents.md` keeps its `[agents]` entry as a manual instruction. `AGENT=kilo scripts/agents-devices.sh android` still runs its feature, with Kilo installed by npm by hand.
`scripts/agents-devices.sh` sets up a fake crate and a group of three devices, hosts the agent on a headless node and runs
`tests/features/agent_devices.feature` against the tablet or the Windows VM. Without an editor,
`cargo run -p taco-node-runner --example agents_probe -- --group-dir DIR list|start|approvals|allow|review|accept ...` does the same from a
device of the group. The scripted agent of `taco-agents` (`taco-fake-acp-agent`) replaces the model in the tests.

## The editor in the browser

The web build opens a session that a node holds, in Firefox or Chrome, with editing and rust-analyzer from the node.
The browser is a device of the group: it pairs once with a code the node writes, keeps its key in `localStorage`, and
reaches the node through an iroh relay (a page cannot send UDP). How it works, how to serve it on a LAN and from
outside, and what is not done yet: `docs/web.md`.

```
scripts/build-web.sh                  # web/dist; needs wasm-bindgen 0.2.130 and a clang for wasm32
taco-node init --group-dir G
taco-node run --group-dir G --relay http://192.0.2.10:3340 \
    --web-workspace demo=/path/to/project --web-listen 0.0.0.0:8099 --web-assets web/dist --web-pair-secs 3600
# open http://192.0.2.10:8099/ and paste the code from G/pair.code
```

`scripts/web-session.sh` starts a relay and a node on a fake project, `scripts/web-smoke.sh` runs headless Firefox and Chrome
through the whole flow (pair, open, type, diagnostic, save). The acceptance feature `tests/features/browser.feature` runs the
same on the Driver port with `TACO_DRIVER=browser` (`docs/testing.md`).

## Spike: a Rustaco text area on wgpu

`spikes/text-area` opens a winit window, draws through wgpu (one pipeline, a glyph atlas in an R8 texture, glyphs rasterized by fontdue from the system monospace font) and shows a Rustaco `Document` with a gutter, selection, caret and scrollbar. Keyboard input goes through the Rustaco keymap, IME events and mouse/touch input are wired, and there is no syntax highlighting, no clipboard and no accessibility yet.

Windows:

```
cargo run -j1 -p taco-spike-text --release
```

Checked on Windows 11 with Vulkan on an NVIDIA GPU: the window opens, text typed through the real keyboard (sent with `SendKeys`) appears, and arrow keys move the caret. DirectX 12 was not tried; set `WGPU_BACKEND=dx12` to select it. `TACO_SPIKE_TYPE=text` and `TACO_SPIKE_EXIT_AFTER=n` type into the area and exit after `n` frames, printing the document to stderr.

### Rustaco changes the spike needs

1. A public painter. `Painter` lives in `rustaco-web`, which is not published, so the spike copies the drawing code of `rustaco-desktop` (also unpublished) and draws a `Frame` itself in `src/editor.rs`. `rustaco-view` should export a `Painter` trait (rectangle, glyph run with a style id, clip) and one function that paints a `Frame` into it with the theme colors. Taco then implements only the trait.
2. The input logic as a library. About 150 lines of `src/editor.rs` (keymap context, page and vertical moves through `View::vertical_target`, IME preedit and commit, click counting, drag selection, reveal after edit) are a copy of `DesktopEditor`. They belong in a published crate that takes normalized events.
3. Normalized input events. The spike converts winit keys to `KeyPress` by hand (`key_press`). The `Platform` layer should hand Rustaco one event type, as the spec says.
4. Touch. Tap to place the caret and drag to scroll are written in the spike. Selection handles, scrolling with inertia and the programmer key row are not.
5. Syntax highlighting was left out. `rustaco-syntax` with `engine` compiles tree-sitter C code, which needs the NDK on Android. Theme colors and the style table should be usable without the engine.

Rustaco measures cells from a `Metrics { char_width, line_height }`, so a monospace font is assumed. Wide characters are placed on the grid by the spike with `unicode-width`, like the desktop frontend does.

### Sessions and pairing

A session moves a project between devices in the same state: files including unsaved buffers, tabs, carets, scroll and the panel layout (alpha criterion 2). A device that is cut off ends on a `fork/<device>-<date>` branch and overwrites nothing (criterion 7). The engines are `taco-session` and `taco-identity`; `taco-app` wires them in (`session.rs` runs the coordinator on a thread of its own, `session_app.rs` is the editor's side).

Settings (any layer; the project file `.taco/settings.toml` suits a remote that both devices reach):

```toml
[session]
remote = "https://git.example/me/project.git"   # the project's own repository, or a private one
adapter = "http"                                # "git" uses the git command line (desktops)
token_env = "TACO_SESSION_TOKEN"                # the environment variable that holds the token
```

The token is read from that environment variable and never shown or written; the platform keystore is still to do. The project must be a git checkout whose `HEAD` the remote has. The identity folder is `node/` next to `machine.toml` (`device.key`, `group.state`, `group.lock`, `group.inbox/`, `group.seen`), the group folder of the node of this device; an older `identity/` is moved there at the start. A folder that still holds a `group.key` belongs to a group of a version before round ten: it is not migrated, and the group has to be created again.

Palette commands: `Device: Pair a device (QR code)`, `Device: Join a group (scan or type the pairing code)`, `Session: Open`, `Session: Take session`, `Session: Release session`, `Session: Open fork`, `Session: Snapshot now`, `Session: Show state`. The status bar shows the state (held, cut off, on a fork branch, released, offline), whether something waits to be pushed and the age of the last snapshot. When another device holds the session the editor asks: wait, take it (that device turns read-only and saves its work on a fork branch) or open a fork.

Pairing: the first device runs "Pair a device". On a device in no group it first opens the window "Recovery code of the new group" with the 12 words that remove devices later; the group is created when the words are confirmed. "Pair a device" then opens a window or dialog with the QR code and, under it, the code as text (`taco-pair:1:...`, one use, five minutes) and a "Copy code" button. While the code is shown, the device is reachable for pairing through the relay of its settings (an iroh endpoint made for that code, no port opened, no firewall rule needed) and on a TCP port of the local network; "Join a group" tries both at once (`docs/relay.md`, "Pairing through the relay"). The QR code is drawn by the editor's Pair dialog on every platform and by the tray (on Windows `apps/taco-tray/src/pairwin.rs`, a small Win32 window with the picture, the text, "Copy code" and "Close"; on Linux `apps/taco-tray/src/pairkit.rs`, the same content drawn with the kit, which Windows runs as well with `TACO_PAIR_WINDOW=kit` until it has been checked by hand there; the code is on the clipboard when either opens). The second device runs "Join a group". On a tablet the dialog has "Scan QR code": it opens the camera (`ScanActivity`, below), reads the QR code and joins at once, the same join as a typed code. Where there is no camera view the code is typed or pasted. `TACO_PAIR_HOST` and `TACO_PAIR_PORT` set the advertised address and port (a device behind a port forward), `TACO_PAIR_CODE_FILE` writes the code to a file for scripts.

Scanning on Android: the camera screen is a small Java activity, `pl.taco.editor.ScanActivity` (`apps/taco/android/app/src/main/java/pl/taco/editor/ScanActivity.java`), not Rust, because the preview needs a `TextureView` and the runtime permission dialog belongs to an `Activity`; the main activity is a `GameActivity` that draws everything itself and has no place for a camera preview. The activity asks for `CAMERA` at run time when "Scan QR code" is pressed (the manifest marks the camera as not required, so the app installs on devices without one), shows a Camera2 preview and hands the Y plane of a frame, at most every 150 ms, to Rust through a native method (`apps/taco/src/android_scan.rs`). The decoder is Rust: `taco_identity::scan_luma` (`rqrr`, MIT) reads the frame and accepts only a text that `PairingOffer::decode` takes, so a QR code of anything else shows "That QR code is not a Taco pairing code." on the camera screen and the camera keeps looking. The answer travels back as one text (`code:...`, `cancelled`, `nocamera`, `denied`, `error:...`, `taco_platform::QrScan`), and the Join dialog shows one line for each failure: "Camera access is denied. Allow it for Taco in the Android settings, or type the code.", "This device has no camera. Type the code instead.", "The camera did not work: ... Type the code instead.". The typed path stays. Without a camera in reach a frame cannot be read here, so the device check covers the permission prompt (allow and deny), the preview and the frames reaching the decoder; the decoding itself is tested on rendered codes, scaled, low-contrast, padded and turned (`crates/taco-identity/src/qr.rs`). Some codes hold a patch that the reader takes for one of the corner squares, and then it reads nothing; so `QrMatrix::encode` reads every new code back, in all four quarter turns, and draws it with another mask when that fails.

Leaving a group: "Leave this group" (the Group panel, or `Group: Leave this group` in the palette, and in the tray menu) asks first. Then the node of the device stops and the files that make it a member are removed from its group folder: `group.state`, `group.seen`, `group.inbox/`, `peers.known`, `self.addr`, `peers.git` and `session.git` (and a `group.key` left by a version before round ten). The device key (`device.key`) stays: it is the identity of the device and no secret of the group, so the same device can create a group or join one afterwards under the same id; `peers.txt`, `machine.toml` and `relay` are the owner's own files and stay as well. A device that is alone in its group is told that leaving deletes the group, because no other device holds its device list; a device with company is told that the others keep the group and show it as offline until it is removed with the recovery code (the other devices are not told, and its entry stays in their list until then). The editor, the tray and the node of the tablet do the same removal (`GroupConnector::leave`: in the tablet's own node `Lazy::leave`, on a desktop the editor asks the tray over the local link, `Op::Leave`, and the tray stops its node, removes the files and waits for a new group); no node starts into the old group, because a node starts only when `group.state` exists.

Touch: a long press on a text field or the text area opens a small menu with Paste, Select all, Copy and Cut (`taco-platform`, `UiShell`), because the paste key of a keyboard was the only way to paste on a tablet without a hardware keyboard (the soft keyboard's own clipboard may be off, as it is on the test tablet). The menu runs the same shortcuts the keyboard would and takes the text from the system clipboard.

Phone layout: a window whose short side is under 600 logical px (a phone, in either orientation, or a desktop window dragged narrow; a tablet is not) shows one panel at a time under a top bar with a burger button (the File, View, Go and Settings menus) and a button that names the panel and lists all of them. A swipe from either edge of the panel, or on the status line of the bar, goes to the next or previous panel in the order of the rail and stops at the ends; the panel button does the same without a gesture. The rule, the swipe and what is not checked are in `docs/look.md` (Phone layout), the tests in `crates/taco-app/tests/phone.rs`. No phone was available: the layout is tested on synthetic touches and rendered offscreen at 412 x 915.

Tests: `cargo test -p taco-app --test sessions` runs two instances of the application against a bare repository served by `git http-backend` (needs `git` and `python3`; `TACO_REQUIRE_GIT=1` turns a skip into a failure): handover with unsaved buffers, tabs, carets and scroll with the time measured, a device cut off by a TCP proxy ending on a fork branch, and pairing through the dialogs.

### Android

The spike library builds as a `cdylib` with an `android_main` entry for winit with the `android-game-activity` feature (GameActivity, not NativeActivity). `spikes/text-area/android/` holds a Gradle project whose `MainActivity` extends `GameActivity` from `androidx.games:games-activity`. **No APK has been built, and nothing was tested on a device.**

State of this machine (checked 2026-11-30):

| Needed | State |
|---|---|
| Android SDK | present at `%LOCALAPPDATA%\Android\Sdk`: platform `android-37.0`, build-tools 36.0.0, platform-tools |
| Android NDK | missing (no `ndk` directory) |
| SDK command-line tools (`sdkmanager`) | missing |
| `aarch64-linux-android` Rust target | missing (installed: `x86_64-pc-windows-msvc`, `wasm32-unknown-unknown`, `thumbv7em-none-eabihf`) |
| `cargo-ndk`, `cargo-apk`, `xbuild` | missing |
| JDK | OpenJDK 21 present |
| Gradle | not checked, the Android Gradle plugin needs it or a wrapper |

Steps to finish:

1. Install the command-line tools from Android Studio's SDK Manager, or unpack Google's `commandlinetools` into `Sdk\cmdline-tools\latest`.
2. `sdkmanager "ndk;27.2.12479018" "platforms;android-35"` (the NDK is about 1 GB), then set `ANDROID_NDK_HOME` to `Sdk\ndk\27.2.12479018`.
3. `rustup target add aarch64-linux-android` and `cargo install cargo-ndk`.
4. From the repository root: `cargo ndk -t arm64-v8a -o spikes/text-area/android/app/src/main/jniLibs build -j1 -p taco-spike-text --release`.
5. In `spikes/text-area/android`: `gradle wrapper` once, then `./gradlew assembleDebug` and `adb install app/build/outputs/apk/debug/app-debug.apk`.
6. On the tablet, check what the spec's first task asks: touch, the soft keyboard, and IME composition. The spike handles both `KeyboardInput` text and `Ime::Commit`, and a device may deliver the same text through both, which would type it twice. This is open question 17.3 in the spec.

The Gradle files and the version numbers in them (Android Gradle plugin 8.7.3, `games-activity` 4.0.0) were written without running Gradle and may need adjusting.

Fonts on Android: the spike asks `fontdb` for a monospace face among the system fonts and tries Droid Sans Mono, Noto Sans Mono, Roboto Mono and Cutive Mono by name. It has not been run there, and a bundled font may be needed.

## Licenses

MIT. `deny.toml` allows permissive licenses only (MIT, Apache-2.0, BSD-2/3, ISC, Zlib, Unicode-3.0 and a few similar); `cargo deny check` passes. GPUI (Apache-2.0) may be read for ideas, and no code is copied from Zed's GPL crates.

## Phase 2: taco-render, taco-ui and the gallery

Since 2026-12-04 the code described below lives in `object-kit-apps` (https://github.com/object-pl/object-kit-apps, MIT), the Rust counterpart of the React kit `@object/kit-editor`, which Taco depends on as a git dependency pinned to a release tag (`Cargo.toml`, `[workspace.dependencies]`). `taco-render` and `taco-ui` are shims that re-export it under the old paths; `taco-ui` also holds the eight themes of Taco (Light and Dark come from the generated tokens of the kit, the other six are Taco's own). The tests moved with the code.

`taco-render` draws a `Scene` (quads, borders, glyph runs, clip rectangles, layers) through wgpu. A `Frame` groups the primitives into batches (one pipeline and one scissor rectangle each), glyphs are rasterized by swash into an RGBA atlas on first use (colour emoji included), and text is shaped by parley with the system's font fallback (decision D1 of the roadmap). `Renderer::render_to_image` draws without a window.

`taco-ui` builds an element tree from entity state every frame, lays it out with taffy, paints it into a scene and builds the AccessKit tree from the same elements. Widgets: panel, split, tabs, virtualized list, tree, single-line input, menu and popup anchored to a rectangle, status bar, button, switch and the Rustaco text area. Rustaco's `Painter` and `InputController` do the painting order and the input logic of the text area (`rustaco-view`, `rustaco-input` from the `taco-phase1` branch of https://github.com/object-pl/rustaco, until they are published). `A11yTree` is the test helper: `tree.expect(Role::Tab, "lib.rs")`, `tree.dump()`, `tree.validate()`.

Gallery on Windows:

```
cargo run -j1 -p taco-gallery --release
cargo run -j1 -p taco-gallery --example screenshot -- out.png 1280 800 1 [hc] [menu] [type=sa]
cargo test -j1 -p taco-gallery
```

Gallery on Android (APK, from `apps/gallery/android` after `cargo ndk -t arm64-v8a -o apps/gallery/android/app/src/main/jniLibs build -p taco-gallery --release`): `./gradlew assembleDebug`. Keys of the gallery: Ctrl+Alt+H toggles high contrast, Ctrl+Alt+M reduced motion.

## The group panel

`View: Show group` (`Ctrl+Alt+G`, the rail button "Group", View > Group) lists every device of the group: this device first, then the others by name. The editor reads the list from the node it hosts (`Node::group_connector()`), which fills it from its gossip cache, the signed device list of the group and its own settings, so the panel never waits for the network. It is refreshed once a second while it is shown. The header and the label of the rail button say how many devices answer ("2 of 3 online").

Each device is a row of a tree that opens into lines:

| Line | Content |
|---|---|
| the row | name, `(this device)`, `id` and the first eight characters of the device id, form factor, `online` or `offline, last seen 2 min ago` or `offline, not seen yet`, `paused`, `asleep`, the number of running tasks |
| Takes / Refuses | the work kinds (`build`, `test`, `format`, `agent`, `lsp`, `shell`) the device accepts and the ones it excludes with `[[exclude]]` in its `machine.toml`; a kind excluded for one project is listed as `build (not for demo)` |
| Paused | the owner paused the node in the tray: it declines every announcement and finishes its tasks |
| Hardware | system, architecture, cores, memory, mains or battery power |
| Runs | for this device each task with its command and run time, for another device how many tasks run |
| Warm projects | projects with a warm worktree on the device |
| Language server | the servers this device runs for the others (known for this device only) |

State is never told by colour alone. An online device has the "wifi" icon and the word "online", an offline one the crossed icon and "offline" with the time since it last answered, a paused one the pause icon and "paused". The offline device keeps the capabilities it last announced. Devices that answer are opened at the first sight; the person closes and opens rows with Left and Right, as in the explorer.

What a device takes travels in the labels of its gossip (`no:build`, `no:lsp`, `paused`), so the format of gossip did not change and an older node in the group is still understood. Only exclusions that hold for every project are announced; the exclusions for one project are known only for this device. The gossip also carries only how many tasks run on another device, not which.

A device that has no node (a browser, or a desktop where the node package is not installed) has no list: the panel says so and has buttons for `Device: Pair a device (QR code)` and `Device: Join a group`. In a group the panel ends with "Rename this device" and "Leave this group", and, when another device is selected, "Remove {name} from group..." (for example "Remove tablet from group..."), which asks for the recovery code; a browser shows no remove button. A node that runs in no group yet shows the same buttons, and notes (a group that was not taken over, a tray that does not answer) appear above the list. A group with this device alone shows the pairing button under the list.

### Device names

A device is called what its system calls it, in this order: the name the owner chose (`[device] name` in the `machine.toml` of the node), on Android the device name of the system (`Settings.Global` `device_name`, shown in Settings, About tablet, Device name), then `Settings.Secure` `bluetooth_name`, then make and model (`Build.MANUFACTURER`, `Build.MODEL`, as `Samsung SM-X200`), on a desktop the computer name in lower case (`COMPUTERNAME`, so `laptop-x1`), and last the form factor (`tablet`, `device`). The choice is `taco_pair::naming`; the Android reader is `taco-platform-android` and sits behind the trait `SystemNames`, so the order is tested without a device. The name is used when the device creates or joins a group and by the node as its name in gossip.

Where the name is kept. The member lists in `group.state` are signed with the recovery key and hold no names. The `Add` entry that the introducer signed holds the name the device gave in its join request. A device that is renamed signs its own record (`DeviceRecord`, context `taco/device-record/1`: group, device, name, machine hint, time) with its device key, and a later rename signs a newer one; the code is not needed. The device that creates the group signs its first record at creation. Until a record arrives the group shows the name of the `Add`, and after a new epoch the short id. The record rides inside the `GroupState` that the hello of PR #66 already exchanges, so every node that hears it merges it and saves the state, and a node that later hears the state of another node passes it on. A record counts only when it verifies, its signer is the device it names, that device is a member, the name is clean (no control characters, 1 to 64 characters) and it is newer than the one held. The newest record of a device wins, in any order of merging, so the nodes end with identical bytes. A record never adds or removes anyone. A device cannot rename another because it cannot sign for it; a record signed by another device is dropped.

At start the node compares its own name with the one the group shows for it and signs a record when they differ. That is how the two tablets that joined as `tablet` take their system names without pairing again, as soon as they run this version.

"Rename this device" (the Group panel, or `Device: Rename this device` in the palette, on every platform) asks the node of the device: it writes `[device] name = "..."` to its `machine.toml` (the rest of the file stays) and announces the new name at once. A desktop editor asks the tray over the local link (`Op::Rename`), the tablet's own node does it directly.

### The same device joins again

A device that loses its key (Taco was reinstalled, or its data was cleared) gets a new key when it pairs again and joins as a new device. Its old entry stays in the group as a device that is never online, until it is removed with the recovery code. The introducer recognizes the case by a machine hint and names the old entry in the pairing dialog.

The hint is a SHA-256 over a fixed context string, the group id and an identifier that the platform keeps across reinstalls: on Android `Settings.Secure.ANDROID_ID` (read through JNI by `taco-platform-android`, installed by `install_machine_id`), on Windows `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid`, on Linux `/etc/machine-id` (else `/var/lib/dbus/machine-id`), on macOS `IOPlatformUUID` from `ioreg`. The raw value is read in `taco_pair::machine` and never stored, logged or sent. The group id is part of the hash, so one machine has a different hint in every group and the hint says nothing about the platform id. `TACO_MACHINE_ID` replaces the raw value (for a test machine or a virtual machine cloned from an image that shares one). A device without an identifier sends no hint and is not recognized; nothing else changes for it. An ANDROID_ID changes with a factory reset and a Windows MachineGuid with a reinstall of Windows, so those devices join as new ones.

The hint recognizes and never authorizes. The joining device sends it in the join request, after the token (the request is signed with the new key, as before). The introducer writes it into the `Add` it signs for the new device, and a record the device signs later for a rename (`DeviceRecord`, see "Device names") keeps it. A device that creates a group writes its own hint into its first record. A request without a hint joins as any other.

On pairing the introducer compares the hint of the request with the hints of its members, leaving out itself and the joining key, and takes the member added last when several match. The device joins as a new one in every case; nothing waits for an answer. When a member matches, the editor's Pair dialog (on a desktop and on the tablet) and the tray's pairing window add a line under "Device ... joined the group": "It is on the same machine as "<name>", which is still in the group. If that entry is the old key of this machine, remove it with the recovery code." The old entry leaves with "Remove <name> from group..." in the Group panel or `taco-node group remove`. A request without a hint, or one that matches nobody, gets no such line.

The new device joins under the name of its request, not the name of the old entry. At its first start its node compares its own name with the one the group shows and signs a record when they differ (see "Device names"). Nothing writes the old name into `machine.toml`.

Tests: `cargo test -p taco-identity` (hint hashing, per group, the hint carried into the `Add`, the same machine named and added as a new device), `cargo test -p taco-pair` (the whole exchange over loopback with fake machines: the same machine with a new key, no hint, another machine) and `cargo test -p taco-app --test sessions` (the Pair dialog's line about the earlier entry, and no line without a hint).

### Idle connections sleep

A connection to another device is closed after 60 s without Taco traffic (`IDLE_CLOSE` in `taco-net::presence`, closed by the side that dialed it) and dialed again by the next real action: a task, a shell, a language server, a bid, a hello. Nothing keeps an idle connection open, and the QUIC heartbeat of iroh ends with the connection. The iroh relay connection of the endpoint stays, except in the app on Android while it is in the background (below); a node without a relay has no always-on link. The first message after sleep takes one handshake (tens of milliseconds on a LAN). A dial that lasts longer than 300 ms (`CONNECTING_AFTER`: a device behind a relay, a device that went offline and is tried again) shows as "connecting..." until it succeeds or fails, in the Group panel and where the action was started (below); a dial that is over sooner is never shown.

The panel shows a device in one of four states, and a paused node besides. They follow from how long ago anything was heard from it and from the dials that failed since, so a device does not flip between them on a single missed message.

| State | When | Row |
|---|---|---|
| online | heard from within 70 s: the connection is open or was closed a moment ago | `online` |
| idle | the connection sleeps; heard from within 10 min; reachable on demand | `online, idle` |
| connecting | a dial to the device has lasted longer than 300 ms, whatever it was before | `connecting...` |
| offline | three dials in a row failed, or nothing was heard for 10 min | `offline, last seen 12 min ago`, and under it the reason of the last failed dial |

Any message from a device makes it online again. A peer that fails is dialed again after 1 s, 2 s, 4 s and so on up to 5 min (`backoff`); a dial to one peer never waits for a dial to another, because every peer has its own connection lock and its own dial.

Each state has its own word, and the words are the accessible name of the row (a screen reader reads `epsilon, id eeee5555, laptop, online, idle`). An idle device is reachable on demand, so it looks like an online one: the wifi icon in the text colour, with `idle` after `online`. Only an offline row says when the device was last seen. Connecting is the spinner in the cue colour, offline the crossed wifi in the disabled colour, paused the pause icon in the note colour (`DeviceState::icon` and `DeviceState::tone` in `taco-app::group_panel`).

### Connecting, where an action was started

A task, a remote shell and a language server on another device may need a device whose connection sleeps. While that dial lasts longer than 300 ms, the place where the action was started says so: the status line of the Tasks panel reads `build: connecting to beta...` (and the "why here" line `Connecting to beta...`), the Terminal panel where the shell will be reads `Connecting to beta...` instead of `Opening a shell on beta...`, and the status bar says `Connecting to beta...` once for a language server, a shell or a task. It ends with the dial: with the terminal, the server or the placement, or with one line: `Could not open a shell on beta: cannot connect to 1a2b3c4d: timed out`, `rust-analyzer could not start: ...`, and in the Group panel the line `Last attempt to connect failed: ...` under the device. The node decides whether a dial shows (`Dials::connecting`: one is going on and is older than 300 ms), so no view flickers for a handshake of a few milliseconds.


What an idle device sends, and who decides it:

| What | Size | Interval | Decided by |
|---|---|---|---|
| gossip (state of this node, answer with the state of the peer) | the node state, small (capabilities, load, warm projects), one request and one answer | every 2 s for 30 s after a task, a bid, a report or a cancel; one round every 5 min when idle, and in the background of a desktop; none while the Android app is in the background | `Pace` in `taco-net::presence` (`gossip_interval`, `--gossip-ms`) |
| state update (the same gossip request, sent once) | one request and one answer | once when the node goes to the background or comes back, or is paused or resumed, to the peers it is connected to | `ContractNet::announce_state` |
| hello (own address, signed device list, addresses of known peers) | the device list and addresses, a few kB | once per peer and 5 min, sooner when the device list changed | `ContractNet::greet` |
| QUIC keep-alive and ack packets (30 to 110 bytes) | 30 to 110 bytes | 5 s while a connection is open, which is at most 60 s after the last traffic | iroh (`HEARTBEAT_INTERVAL`) |
| path probes (hole punching, relay upgrade) | small probes up to full 1200-byte packets | while a connection is open; the timing is iroh's and Taco does not set it | iroh |
| relay ping | tens of bytes | 15 s, to the home relay only | iroh |

The log of the app on Android and the log of the editor on the desktop keep Taco's lines at `info`; the iroh, QUIC and relay crates log from `warn` up.

### Foreground and background

A node tells the group at once when it changes where it is, instead of waiting for the next idle round: a node that goes to the background (or comes back), and a node that the owner pauses (or resumes), sends its state once to each peer it has a connection to (heard from within 70 s; a sleeping connection is not woken for it): `ContractNet::announce_state`, one small gossip request each. In the background the state carries the label `background`, so the other devices show the node as idle (`online, idle`) within seconds, and as online again when it returns. The connections that carry nothing are closed after the news has gone out.

On Android the app tells its node when it goes to the background (`Lifecycle::Paused`): connections that carry nothing are closed (after the one message above) and gossip stops until the app comes back or a request arrives (`Background::Silent`).

On the desktop the node is the tray, and the editors are other processes that reach it over the local link (`ipc.json`, authentication unchanged). An editor sends the operation `foreground` (`{"op": "foreground", "foreground": true, "editor": <pid>}`) when its window gains or loses the focus, and repeats it every 30 s. The tray counts as being in the foreground while an editor reported that it is in the front, or while the last window lost the focus less than 30 s ago, so that a look at the browser closes nothing (`taco-node-runner::attention`). When every window has been unfocused for 30 s, when an editor has not reported for 90 s, and when no editor is open, the node behaves as in the background: idle connections sleep and gossip runs at the idle pace, one round in 5 min (`Background::Idle`). It still accepts tasks, bids, answers every call that arrives and keeps its relay connection; only what it starts itself is quieter, and a real action (a task, a bid) speeds it up as always. An editor of an earlier version reports nothing and polls the node every second, which holds the foreground while it does; a node of an earlier version answers `foreground` with an error (or closes the connection) and the editor ignores it. A window that comes back to the front tells the node at once. The desktop window reports focus changes as `Paused` and `Resumed`; a pause shorter than 2 s neither rescans the project nor writes a line to the status bar.

### The network in the background

On Android the app closes the network of its node while it is in the background and opens it again when the app returns. On the desktop nothing closes: the tray accepts tasks for the group and keeps its endpoint and its relay link (the policy is `taco_node_runner::suspend::SuspendPolicy`, on by default only when `target_os = "android"`).

iroh 1.5.0 (the version in `Cargo.lock`) cannot suspend the home relay of a running endpoint. `Endpoint::insert_relay` and `remove_relay` only change the relay map that net reports use: the home relay is kept when its entry leaves the map (`handle_net_report_report` puts the current home relay back into a report that has none, and `reap_active_relays` starts the actor of the home relay again), and the relay actors are only stopped when the endpoint closes (`close_all_active_relays` is called from the shutdown of the relay actor and nowhere else). `network_change` and a rebind only ping the relay connections. The only way to end the relay link, with its ping every 15 s to the home relay, is to close the endpoint.

The sequence on Android, with the times in `taco_node_runner::suspend` (`BACKGROUND_GRACE` 30 s, `ACTIVE_WAIT_CAP` 10 min):

- The app goes to the background. As before, the node says `background` in its state to the connected peers and lets idle connections sleep.
- After 30 s in the background the app looks at what is going on: a task running or announced here, a remote shell or a language server opened on another node (or hosted here), an agent call, an open pairing dialog (the app reports it with `GroupConnector::set_busy`). While something is, the app looks again every second and the network stays open. Ten minutes after the grace period it closes anyway, and the work that was going on ends with an error: a shell prints `[the link to <node> was lost: the network was closed while the app was in the background]`, the log of the app says what was cut off.
- When nothing is going on, the node announces `background` once more (`ContractNet::announce_state`), closes every connection with the code 410 and the reason `background` (`Node::close_for_background`), then closes the endpoint, which ends the relay link, and stops. The device key stays in the folder.
- A peer that sees a connection end with that reason (`taco_net::presence::Away`) shows the device as idle ("online, idle") and not as offline, whatever its failed dials say, until the device is heard from again or the offline threshold of 10 min has passed. A peer that was not connected at that moment reads the `background` label of the last state it heard and treats a device that stopped answering the same way.
- The app returns to the front. The node is built again from the same folder in a thread of its own: the same device key, the same relay settings, a new endpoint with new ports. `self.addr` and the peer line are written again, the node says hello to the peers it knows (`peers.known`, `peers.txt`) and gossips at once without the `background` label. The peers learn the new address from the hello and find a device behind a relay by its id. The Group panel shows the devices as "connecting..." until the first answers; a language server, shell or agent call started in that moment waits up to 20 s for the node, and a task started on the window's thread says "Connecting to the group: try again in a moment".

Nothing holds a handle of the closed endpoint: the connectors of the app always go to the node that runs now, and the layers (the transports of `taco/node/1`, `taco/lsp/1`, `taco/shell/1`, `taco/agents/1`, the server and the services on them) belong to the node that stopped and are rebuilt with the new one.

The cost: while the app is in the background for longer than 30 s (and nothing holds the network), the tablet cannot be reached by the group: a task, a shell or a language server started from another device finds it idle but does not get an answer until the app is in front again. The first action after the return takes a moment: the endpoint is bound again and the home relay is connected before the peers are greeted (a second or two on a LAN, longer behind a relay). Android's own power management still decides what happens to the app while it is in the background; the app no longer keeps a link of its own open there.

## A shell on another device

A device that has no PTY (the tablet, the browser) cannot run a terminal itself, and a desktop may want one on a stronger or a different machine. `Terminal: New terminal on...` (palette, View > Terminal, and the button in the empty Terminal panel of a device with no PTY) lists the devices of the group that are online, not paused and do not refuse shells, and opens an interactive shell on the one chosen. The Terminal panel then shows it like a local terminal: keys, pasted text (`Ctrl+Shift+V`), resize, `Ctrl+C` (the byte 3 through the remote PTY) and the exit code, and its title is "Terminal on <device>". Restarting the terminal or closing the editor ends the shell on the node.

How it works: the node offers the service `taco/shell/1` (`apps/taco-node/src/shell_host.rs`) next to `taco/lsp/1`, over the same encrypted and compressed node-to-node transport; only devices that are admitted to the group reach it. The exchange is request and response like the language server service (`Open`, `Send` and `Poll` with byte offsets, `Resize`, `Close`), so a lost answer loses nothing and a short interruption of the link does not end the shell; a link that stays down for 45 seconds ends it with a line in the terminal. The client names no program and no folder.

- **Where the shell starts.** In the node's warm worktree of the project (`<group dir>/work/<project>`) when it has one, otherwise in the home folder of the user the node runs as. The shell is the `[shell] program` of `machine.toml`, else `$SHELL`, else `sh`, and PowerShell on Windows. It starts with `TERM=xterm-256color`.
- **Refusing.** The owner of a node refuses shells with `[[exclude]] kind = "shell"` in `machine.toml`. With a `project = "name"` the node refuses a shell opened for that project only. A paused node (tray) takes no new shell either. The refusal is the error of the open, with its reason, and a line in the node log (`shell: refused for <device>`). The editor's own node excludes shells (and every other kind), so a tablet never hosts one. The tray's "Exclusions" template mentions the kind. The exclusion for every project is announced in the gossip like the others, so the group panel lists `shell` under "Refuses" and the picker leaves the device out.
- **Limits.** Eight shells per node, a shell whose client has not called for 90 seconds is ended, and the output a slow client has not fetched is kept up to 4 MB. What is typed and what the shell writes is never logged; the log has one line when a shell opens and one when it closes.
- **Trust.** Admission to the group is the only check: a device in the group can open a shell as the user the node runs as. A node whose owner does not want that excludes the kind.

The browser build has no node connection of its own yet, so it shows the message and cannot open a shell; that needs the browser's session transport to carry the service.

Tests: `cargo test -p taco-node-runner --test shell` (two nodes in one process: typing and output, size, `Ctrl+C`, exit code, the starting folder, refusal by exclusion, by project and by pause, closing) and the headless UI tests in `crates/taco-app/tests/ui.rs` (`new_terminal_on_...`, `keys_paste_resize_and_ctrl_c_...`, `a_device_without_a_pty_...`).

## Tasks and the test explorer

Two panels at the bottom of the editor (Ctrl+Shift+B for Tasks, Ctrl+Alt+T for Tests, also the buttons in the panel header). The tasks are `cargo build`, `cargo check`, `cargo test` and `cargo run` for a project with a `Cargo.toml`, and whatever `.taco/tasks.toml` adds:

```toml
[[task]]
name = "Build release"
kind = "build"                      # build, test or format
command = "cargo build --release"
pin = "desk"                        # optional: only on the node of this name

[tests]
runner = "cargo"                    # or "nextest"
rust = "cargo test --workspace --exclude slow --no-fail-fast"   # everything before `--`
gherkin = "cargo test --test acceptance --"                      # a cucumber binary; --name and --color are added
features = "tests/features"
```

Where a task runs: on a device that hosts a node of a group (the tablet), the node announces the task, the group bids and the winner runs it on the session's snapshot of the project (unsaved buffers included; without a session, on `HEAD`). In a workspace with several folders, the Tasks panel reads `Cargo.toml` and `.taco/tasks.toml` from the folder of the active file (or the first folder when none is open), shows that folder in its header, and starts runs there. The panel shows the output as it arrives, the node that ran it, the duration and exit code, and the "why here" record with the nodes that dropped out. A desktop without a node runs the task in the project folder. A tablet with no node says so. Up to 4 tasks run at once locally; through a group node, 1 runs at a time and the others wait in the app's queue. Up to 16 tasks can wait in the queue. The panel keeps the last 20 ended runs (full output grid for the newest 5, last 200 rows for older ones). Stop or Ctrl+C in the output cancels the active run in view, or removes the selected waiting run and the later parts of its plan from the queue; it does nothing when an ended run is in view. Tab reaches the task buttons (Enter or Space starts a task) and the list of runs, where Up, Down, Page Up, Page Down, Home and End select an active, waiting or ended run to view.

Compiler messages of a task appear in the Problems panel with the project's paths. In the Tests panel, `cargo test` runs with libtest's JSON output; the tree shows suites, modules and tests with status and duration, a selected failure shows its output and the panic location, and Enter or a click opens the source. Scenarios of `tests/features` are listed with their steps; a step opens its definition (the Rust file under `tests/` that registers a matching regular expression), or its line in the feature file. Buttons: Run all (Rust tests, then features), Rerun failed, Run at caret (a `#[test]` function or a scenario), Run selected (a test, a group or a scenario), Refresh. The filter field matches names and the words `failed`, `passed`, `ignored`, `not run`. A JUnit XML file (a path in the second field) is imported as read-only results. Acceptance scenarios: `tests/features/remote_cargo_test.feature` (two devices and two nodes in one process) and `tests/features/test_explorer.feature`.

## Phase 4: the editor

```
cargo run -j1 -p taco-editor --release -- path/to/folder [more folders]
cargo run -j1 -p taco-editor --example screenshot -- out.png path/to/folder 1280 800 1 open=src/lib.rs palette
cargo test -j1 -p taco-app -p taco-term
```

Keys: Ctrl+P go to file, Ctrl+Shift+P commands, Ctrl+Shift+F find in files (the field at the bottom of the explorer), Ctrl+S save (auto save writes after a second), Ctrl+K Ctrl+O open folder, Ctrl+W close tab, Ctrl+B side bar, Ctrl+J terminal, Ctrl+\ split the editor to the right (View > Editor also has Split down, Focus next and previous, Move file to next panel and Close panel; Ctrl+1, Ctrl+2 and Ctrl+3 focus the editor with that number), Ctrl+Shift+[ and ] fold and unfold, Ctrl+Alt+H high contrast, Ctrl+Alt+M reduced motion, F6 and Shift+F6 the next and previous shown panel; opening a panel puts the focus in it and Escape gives it back to the open file.

Panels: the ten panels (Explorer, Editor, Terminal, Problems, Tasks, Test explorer, Agents, Group, Source control, References) are cards in a split tree. The rail at the left and View > Panels show and hide them; a panel is moved by dragging its header to another panel or to an edge of the window (Escape cancels); the "..." menu of the header has maximize and hide (an editor panel also has Split right and Split down, and Close panel for the extra ones); a double click on the header maximizes and Escape restores. The layout is kept per device in `layout.json` next to `machine.toml`; "View: Reset layout" puts the defaults back. `docs/look.md` has the measures and the rules.

The look (eight themes, the roles of their colours, the 4 px grid, the sizes of cards, headers, icons and window buttons, the focus and splitter rules) is written down in `docs/look.md`; `scripts/windows-vm-look.sh` takes screenshots of it in the Windows VM at 100% and 125% display scaling (150% offscreen, `docs/look.md`).

Accessibility (alpha criterion 6): the text area is exposed to screen readers as a run of text per line with the caret as a selection, a completion list is a list box whose active option is the focus, a diagnostic at the caret is read, and messages are one polite live region. `docs/accessibility.md` says what is exposed, what is checked by machine (UI Automation in the Windows VM with NVDA's own log, `uiautomator` on the tablet, Chromium on the browser mirror, `tests/features/screen_readers.feature` everywhere) and how to check by listening with NVDA and TalkBack. The two weeks of daily use (criterion 1) have their checklist in `docs/alpha-checklist.md`.

The editor on the desktop writes its log to `taco.log` in the configuration folder (`%APPDATA%\Taco` on Windows, 2 MB and one rotated file; `TACO_LOG=debug` for more), panics included; on Android the messages go to logcat.

### Folders and saving

`taco folder...` opens each folder as a workspace; the first is active. `taco` without an argument opens the folder that was open last, and when there is none, or that folder no longer exists, the window is empty with an "Open folder..." button and the list of recent folders. The current directory is not used: a program started from the Start menu runs in its install folder.

On Windows and Linux, "File: Open folder..." (Ctrl+K, then Ctrl+O; also in the File menu) opens the system's folder dialog: the common item dialog on Windows, the XDG desktop portal on Linux (`zenity` when the portal does not answer; both through `rfd`, in `crates/taco-platform-desktop/src/folder_dialog.rs`). The folder becomes a workspace and is made the active one; a folder that is open already is switched to. The dialog runs on its own thread, so the window keeps drawing while it is open. A workspace with unsaved text is not left (`N unsaved files`), except that auto save writes what it may first. The command is hidden in the menus and the palette where the platform has neither a folder dialog nor folders to browse (the browser for now). Android, and a Linux session with neither a portal nor `zenity`, has no dialog that returns a path, so the editor shows its own (`TACO_FOLDER_DIALOG=browse` forces it on a desktop; the folder browser then starts at the home folder and offers the root): "File: Open folder..." opens a palette that lists the folders of the app's files folder and of shared storage (when the app may read it), starts above the open folder, goes into a folder when it is chosen, goes up with `..` and opens the folder it shows with the first row (`Platform::folder_roots`, `PaletteMode::Browse`).

The Linux window is the same code as the Windows one. The application draws its own title bar and the window buttons on both (`client_decorations`), so the frame does not depend on whether the compositor offers server-side decorations (GNOME does not); dragging, edge resizing, minimize and maximize go through winit under Wayland and X11 alike, and the window has no rounded corners or shadow of its own. `TACO_SYSTEM_FRAME=1` keeps the frame of the system instead. A command-line argument may be a path or a `file://` URI, which is what a file manager passes for "Open with" (`%U` in a desktop file), percent-encoding included. The terminal starts `$SHELL` (`sh` without it), the settings live in `$XDG_CONFIG_HOME/taco` or `~/.config/taco`, and the clipboard uses the data-control protocol on a Wayland session that has it and X11 (Xwayland on GNOME) otherwise. Not done on Linux: the folder dialog is not a child of the editor window (the dialog does not stay on top of it under Wayland), a text-input check of IME under Wayland and X11 with a real input method, and "Reveal in file manager".

The last 10 folders are kept per device in `state.toml` next to `machine.toml`, newest first. The list is a separate file because the editor rewrites a settings file without its comments whenever a command changes a value, and `machine.toml` is meant to be edited by hand. "File: Open recent" lists them in the palette and the File menu lists them under "Open folder...". A folder that no longer exists is dropped from the list when the editor starts or when it is chosen.

Auto save is on by default (`auto_save = true`; `false` turns it off). A changed file is written about a second after the last edit, at once when another tab, the explorer or another window takes the focus, when the window is closing and before the workspace is switched. Ctrl+S saves at once, with or without auto save. A file whose buffer was modified when the file changed on disk is a conflict: it stays marked "changed on disk" and auto save never writes it, whatever the focus does; it waits for a second Ctrl+S or "File: Reload from disk". The settings files that open as tabs (machine, group, project settings) are saved with Ctrl+S only, because a half-typed settings file would be applied at every pause. An auto save adds no line to the status bar; the dot on the tab and the "N unsaved" count go away. A session is told that the file was saved and is asked for a snapshot at most every 30 seconds of auto saves. The project's `auto_save` wins over the machine's, which wins over the group's.

Settings are three TOML files and the more specific one wins: the group file (`group.toml`) and the machine file (`machine.toml`) in `%APPDATA%\Taco` or `~/.config/taco` (`TACO_CONFIG_DIR` overrides), and `.taco/settings.toml` in the workspace. Keys: `theme` (`light`, `dark`, `ember`, `tidewater`, `contrast-night`, `dune`, `parchment`, `contrast-day`, or the id of a theme file, see "Your own themes"; `high-contrast` still means Contrast Night; `docs/look.md`), `reduced_motion`, `auto_save` (default `true`), `editor.tab_size`, `files.exclude`, `terminal.shell`, `lsp.rust` (a program, `off`, `node:auto` or `node:<name>`). Settings commands open the files in tabs and apply them on save.

Updates: the editor looks at the signed release feed of its channel at start and every six hours and shows "Taco 0.1.1 is available" with Update now and Later; nothing is downloaded or installed without a yes. `Settings > Check for updates` looks at once, and two check boxes keep `updates.check` (default `true`) and `updates.install` (default `false`, install at a safe moment without the question, read from `machine.toml` only) in the machine file. `docs/updates.md` has the flow on Android (the system's installer and its own confirmation) and on desktops (the Taco installer, started after the editor has closed).

The language server for Rust is rust-analyzer when the workspace has a `Cargo.toml` and it is installed. On Android the editor starts no local language server: it asks a node (`lsp.rust = "node:auto"`, see "Language servers on a node") once it has a group connection, and says nothing when it has none. Syntax highlighting needs no server.

### Your own themes

A theme is a JSON file in the `themes` folder next to `machine.toml` (`%APPDATA%\Taco\themes`, `~/.config/taco/themes`; `TACO_CONFIG_DIR` moves the folder). It has the palette format of `@object/themes`; a role left out is taken from Light or Dark, by `base`:

```json
{
  "id": "night-owl",
  "name": "Night Owl",
  "base": "dark",
  "tokens": {
    "paper": "#101820",
    "text-dark": "#e6edf3",
    "color-accent": "#7fb4f0",
    "color-on-accent": "#101820"
  }
}
```

The theme appears after the built-in ones in `Theme: Choose theme`, and `theme = "night-owl"` in `machine.toml` selects it. Taco looks at the folder about once a second and applies an edit, a new file or a removed file without a restart. A file it cannot read is skipped and one line in the status bar names the file and the reason; a file whose colours miss the contrast checks is shown with one such line. The roles, the contrast rules and the schema are in `docs/look.md` and in the README of `@object/themes`.

What the server gives the text, with the keys:

| Feature | Keys and gestures |
|---------|-------------------|
| Completion | opens after a trigger character or a typed word start; Ctrl+Space asks without typing; Up, Down, PageUp and PageDown move, Enter or Tab inserts (with the item's additional edits; snippets become plain text with the first placeholder selected), Escape closes, a click inserts |
| Hover | the pointer resting half a second on a word; Ctrl+K then Ctrl+I at the caret; a long press on a touch screen. The server's markdown is shown as plain styled text; a key or a click closes it. It also shows the message of a diagnostic under the pointer |
| Definitions | F12 or Ctrl+click goes to the definition, Alt+Left goes back; Shift+F12 lists the references in the References panel |
| Rename | F2 in the text asks for the new name of the symbol under the caret and changes it in every file; a file that is not open opens in a tab, unsaved. In the Explorer, and in a file without a language server, F2 renames the file |
| Code actions | Ctrl+. lists what the server offers for the problem under the caret, or at the caret; Up, Down, PageUp, PageDown and Enter, or a click; Escape closes |
| Signature help | Ctrl+Shift+Space inside a call shows its signature with the current parameter, and follows the typing until the call ends; Escape closes |
| Formatting | Shift+Alt+F formats the file, in one undo step |
| Refused edits | an answer of the server for a text that changed since, for a read-only text or for a file outside the workspace changes nothing, and the status bar says why |
| Problems | diagnostics are underlined in the text (red for errors, orange for warnings); F8 and Shift+F8 step through them; the Problems panel (Ctrl+Shift+M) links each entry to its position |

The diff view opens as a tab. "File: Compare with saved" compares the active buffer with its file; "Source control: Changes (git)" (Ctrl+Shift+G) lists the files git reports (it runs the `git` program in the workspace folder, so it needs git installed) and opens the diff of the one you choose. A diff is a list of changes: F7 and Shift+F7 move between them, "Side by side" switches the layout, and each change has buttons. "Revert" puts the old lines back in the buffer (or in the file, when it is not open); "Stage" applies that one change to the git index. Unchanged stretches longer than six lines are folded and open on a click.

For tests and device runs `lsp.rust = "taco-fake-lsp:in-process"` starts a scripted server inside the application (cargo feature `fake-lsp` of `taco-app`, on in the `automation` build of `apps/taco`), which answers from the words of a file; it is what the acceptance scenarios for these features use, also on Android.

What the editor takes from the platform (`taco-platform`):

- Clipboard: Ctrl+C, Ctrl+X and Ctrl+V in the text area and in every input use the system clipboard; the terminal pastes with Ctrl+Shift+V or Shift+Insert.
- Files: the folders of the tree are watched. A file or folder created, removed or renamed outside updates the tree. An open file without unsaved changes is reloaded when it changes on disk. An open file with unsaved changes keeps its text, its tab says "changed on disk", the first Ctrl+S refuses and the second overwrites; "File: Reload from disk" takes the disk's text. Folders hidden by `files.exclude` (`target`, `.git`) are not watched. When the app comes back from the background it compares the tree and the open files with the disk once more. Saving writes a temporary file in the same folder, syncs it and swaps it into place, keeping symbolic links, permissions and extended attributes, so a crash or a full disk does not leave half a file (`taco-fs`). A file with several hard links, or one whose permissions cannot be given to a new file, is overwritten in place; the complete new text is in the temporary file (`.taco-save-*.tmp`) until that is done, and stays there when it fails. In a folder that takes no new files there is no such copy.
- Terminal: the shell runs on the platform PTY (ConPTY on Windows, a Unix PTY on Linux) and the PTY follows the size of the panel. Android has no PTY: its Terminal panel offers `Terminal: New terminal on...`, a shell on another device of the group (see "A shell on another device").
- Lifecycle: pausing (focus lost, Android's `onPause`) takes a session snapshot and appears as a line in the status stream; resuming rescans the tree.
- Insets and the soft keyboard: from `taco-platform-android`; the keyboard keeps its copy of the focused text area in step with the document.

### Android

```
cargo ndk -t arm64-v8a -o apps/taco/android/app/src/main/jniLibs build -p taco-editor --release
cd apps/taco/android && gradle assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

The app creates its workspace folder when it starts: `/sdcard/Android/data/pl.taco.editor/files/workspace`. Start the app once before pushing files, then:

```
adb push my-project/. /sdcard/Android/data/pl.taco.editor/files/workspace/
```

A folder made by `adb shell mkdir` before the first start belongs to the shell user, and the app may not see what is in it; the app's own folder is the one to use. To open another folder the app can read, start it with the intent extra `folder` (the first start after a stop; a running app does not read a new intent):

```
adb shell am start -S -n pl.taco.editor/.MainActivity --es folder /sdcard/Android/data/pl.taco.editor/files/my-project
```

The folder named by the extra is the active workspace and the default workspace folder is the second one (Workspace: Switch workspace in the palette). Without the extra the app opens the folder that was open last, like the desktop, and the default workspace folder on the first start.

`cargo ndk` and Gradle build an APK signed with the debug key; the release APK of a release is signed with the release key, so a debug build cannot replace an installed release (Android refuses with `INSTALL_FAILED_UPDATE_INCOMPATIBLE`; `adb uninstall pl.taco.editor` first, which removes the app's own data). `TACO_VERSION_CODE` raises the version code of a debug build (default 1). The pull request CI builds this APK (`taco-apk` artifact), so a change that breaks the Android build fails the check.

**What Android shares with the desktop, and what it does differently.** The editor, the dock (a double tap on a panel header maximizes the panel; dragging a splitter or a header by finger is `Element::touch_drag` of object-kit-apps 0.3.1, checked in `docs/android-check/`), several Editor panels (the new one goes below when the work area is narrower than 720 px), the View menu with its submenus, themes, auto save, the file tree, tabs, the Group panel, pairing and the remote shell are the same code. The differences: the Terminal panel has no local shell and offers `Terminal: New terminal on...`; the node of the device is hosted in the app (`apps/taco/src/node_link.rs`) and not in a tray, and it starts as soon as the folder `node/` holds a group, so "Pair a device" and "Join a group" need no restart; the window has no title bar, no window buttons and square outer corners (the system draws the frame). Pairing hands over the group and where the introducer's node and the nodes it knows can be reached (`peers.known`, see "Running a task on another machine"), so the tablet sees them without a `peers.txt`; a node that is behind another network still needs a relay or a session remote. The check of 2026-12-04 is in `docs/android-check/`.
