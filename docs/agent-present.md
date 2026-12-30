# Agent Presentation (`taco-present`)

An agent working on a Taco node can direct what the editor shows the user — opening files and placing the cursor, highlighting code ranges, drawing labeled boxes around text ranges or named UI elements, and opening diffs — without ever guessing window positions or pixel coordinates.

All presentation actions are **display-only**: no tool edits files, runs commands, or modifies settings.

---

## 1. Phase 1: Design & Implementation

### 1.1 MCP Tools

Every agent session started by `AgentHost` on a node is provisioned with a per-session HTTP MCP endpoint on loopback:

```
http://127.0.0.1:<port>/mcp/<session-token>
```

The endpoint is advertised to ACP agents via the `mcpServers` list of `session/new` (`name = "taco-present"`, `type = "http"`) and via the environment variable `TACO_PRESENT_MCP_URL` (used by Taco's own `taco-agent` and test agents). Any agent kind that accepts MCP configuration can call the tools directly; `taco-agent` also exposes them natively in its tool list and forwards calls to the same per-session MCP server.

All line and column numbers in tool arguments and responses are **1-based** (`line = 1` is the first line, `column = 1` is the first character of the line).

| Tool | Arguments | Purpose |
|---|---|---|
| `taco_ui_state` | `{}` | Returns what the user currently sees: open editor tabs per pane, active file, visible line range, cursor and selection, visible panels, and valid named UI elements (panels, tabs, visible tree items, buttons). |
| `taco_open_file` | `{ path, line?, column? }` | Opens a file in the active editor, moves the cursor to `(line, column)` (default `1, 1`), and scrolls the line into the top third of the editor; a line already on screen does not move. A path in the session's worktree opens the session's version in a read-only tab named `<file> (session <agent>)`; an absolute path in the editor's workspace opens the workspace's file. See `docs/agents.md`, "Editor tools and the session's worktree". |
| `taco_highlight` | `{ path, ranges: [{ start_line, end_line, start_column?, end_column? }], style: "underline" \| "background" \| "box", tone: "note" \| "cue" \| "warning", label? }` | Anchors editor decorations to text ranges in `path`. Decorations live in `rustaco-core::Decorations` so they move automatically with edits until cleared. When the first range starts on the line the cursor is on (the line `taco_open_file` opened), the editor scrolls so the whole range is on screen if it fits, and to its first line if it does not; other highlights do not scroll. |
| `taco_mark` | `{ target, label? }` | Draws a labeled rectangle in the overlay layer around a named place. `target` is either a text range (`{ type: "range", path, start_line, end_line, start_column?, end_column? }`) or a named UI element (`{ type: "element", kind?: "panel"\|"tab"\|"tree_item"\|"button", name }`, or a shorthand string such as `"panel:Explorer"`, `"tab:main.rs"`, `"tree:src/main.rs"`, `"button:Review changes"`). Pixel coordinates are never accepted. |
| `taco_show_diff` | `{ path, base?, old_text?, new_text? }` | Opens a read-only diff view for `path` reusing Taco's review diff widget. When `old_text` / `new_text` are omitted, the node computes the two sides from the agent's git worktree against `base` (default: merge-base of the agent's branch and the repository's checked-out branch; `"HEAD"` or any valid branch/ref is accepted). |
| `taco_clear` | `{ id? }` | Removes one highlight/mark/diff by its returned `id`, or removes all presentation items created by this agent when `id` is omitted. |

#### Return Format & Errors

Every tool returns a JSON text payload containing:

- `ids`: list of created or cleared presentation IDs (e.g. `["h-1"]`, `["m-2"]`, `["d-3"]`),
- `summary`: a short human-readable description of what is on screen (or queued for the device),
- `ui`: optional condensed view state when known.

Errors return MCP `isError: true` with an actionable message:

- Path outside both the session's worktree and the editor's workspace, or inside `.git` → refused with explanation.
- File not found in the worktree (for `taco_open_file`, `taco_highlight`, text-range `taco_mark`) → refused with path.
- Invalid line/column range (`start_line == 0`, `end_line < start_line`, etc.) → refused with bounds error.
- Unknown UI element name in `taco_mark` → refused with the **list of currently valid element names** (panels, open tabs, visible tree items, buttons) so the agent can correct its call without guessing.
- Unknown `id` in `taco_clear` → refused with active IDs.

---

### 1.2 Data Flow (`agent -> node -> device`)

```
+-----------+    MCP HTTP (127.0.0.1)     +------------+    iroh (taco/agents/1)    +--------------+
|   Agent   | -- tools/call (token) ----> |  AgentHost | <--- PresentSync (1 Hz) -- |  Taco Device |
| (ACP/MCP) | <-- ids + summary/error --- | PresentMgr | -- PresentSyncReply -----> |  (taco-app)  |
+-----------+                             +------------+                            +--------------+
```

1. **Agent → Node**: The agent calls one of the `taco_*` MCP tools over loopback HTTP (`127.0.0.1`). The node verifies the session token, maps it to the owning agent slot, validates paths/refs/targets, computes git diff sides when needed, allocates a monotonic item ID and sequence number, and appends a `PresentCommand` to that agent's bounded queue in `PresentStore`.
2. **Device → Node → Device (versioned poll)**: `taco-app` already polls each agent node once a second, every two seconds while the Agents panel is closed and no session works (`agents_panel.rs`). A small hook in that poll issues a versioned wire request appended to `AgentRequest`:
   - `AgentRequest::PresentSync { version: u16, agent: String, since: u64, ui: Option<UiSnapshot> }`
   - `AgentResponse::PresentSync { version: u16, commands: Vec<PresentEnvelope>, next: u64 }`
   Because `postcard` encodes enum variants by discriminant order and the new variant is appended at the end of `AgentRequest` and `AgentResponse`:
   - **Old devices** never send `PresentSync` and are unaffected by a new node.
   - **New devices talking to an old node** receive `AgentResponse::Error` for `PresentSync` and silently disable presentation polling for that node without interrupting approvals or chat.
   - **Future protocol versions** check `version` (`PRESENT_PROTOCOL_VERSION = 2` since paths of the display tools belong to the session's worktree); unknown versions are ignored safely, so a device and a node of different versions exchange no presentation commands.
3. **UI Snapshot feedback**: Whenever a device is following an agent, its `PresentSync` carries a compact `UiSnapshot` (open tabs, active file, visible line range, cursor/selection, visible panels, and named markable elements). The node stores the latest snapshot per agent so `taco_ui_state` and `taco_mark` validation reflect what the user actually sees.

---

### 1.3 Which Device Shows It & User Control

A user's group may have several devices connected to the same node (laptop, tablet, browser). Presentation is **opt-in per device and per agent**:

- Each agent has a **"Follow agent"** toggle in the agent's detail/chat header:
  - **Default ON** for the agent the user currently has selected.
  - **Default OFF** for agents the user is not looking at, unless the user explicitly toggled Follow ON for that agent.
  - Explicitly toggling Follow OFF for the selected agent suppresses its presentation commands and hides its marks until turned back on.
- **Attribution & dismissal**:
  - Every rendered mark and every entry in the agent's marks strip carries the **agent's name** (e.g. `fix-totals: off-by-one here`).
  - A single **"Dismiss marks"** button in the agent header clears all local marks, highlights, and agent-opened diffs for that agent in one action.
  - Closing an agent-opened diff tab/panel dismisses that diff locally without touching git or files.

---

### 1.4 Anchoring, Resolution & Rendering

#### Text Range Anchoring (`taco_highlight` and range-based `taco_mark`)
- 1-based `(start_line, start_column)` / `(end_line, end_column)` coordinates are converted to character offsets in the buffer's `Rope`. When `start_column` / `end_column` are omitted, the range covers the full line(s) from column 1 to the end of `end_line`.
- Each range is registered as a `rustaco_core::Decoration` under a dedicated owner ID (`AGENT_PRESENT_OWNER`, distinct from diagnostics) with `Stickiness::NeverGrows`.
- Because decorations live inside `TextModel::decorations`, **any user edit automatically moves the anchored range** via `Decorations::apply`.
- If the target file is not open yet when a highlight/mark arrives, the request is retained as pending and attached automatically if/when the file is opened; until then it is reported as **off screen**.

#### UI Element Anchoring (`taco_mark` on a UI element)
- Pixel coordinates are never accepted. Elements are named symbolically and resolved every frame against Taco's own element registry and `cx.rect_of(id)`:
  - **Panels**: panel ID (`explorer`, `editor`, `editor-2`, `terminal`, `problems`, `tasks`, `tests`, `references`, `agents`, `group`, `changes`) or panel title (`Explorer`, `Editor`, `Terminal`, `Problems`, `Tasks`, `Test explorer`, `References`, `Agents`, `Group`, `Source control`), case-insensitive, with optional `panel:` prefix.
  - **Tabs**: open tab path or filename (`src/main.rs` or `main.rs`), with optional `tab:` prefix.
  - **Tree items**: path in the file tree (`src/main.rs`, `README.md`), with optional `tree:` or `tree_item:` prefix.
  - **Buttons**: known UI buttons by their accessibility label (menu titles, rail buttons, panel action buttons, agent controls), with optional `button:` prefix.
- Element rects are re-resolved **every frame** from `cx.rect_of(...)`, so marks automatically follow window resizing, splitter drags, panel docking, and scrolling.

#### Rendering & Theme Tones
- **No hard-coded colors.** All decoration and mark colors come strictly from `Theme` roles (respecting `docs/look.md` color-vision rules — no red/green encoding, always paired with text/badges):
  - `cue` → `theme.cue`
  - `note` → `theme.accent`
  - `warning` → `theme.note` (orange/amber/brown in all 8 Taco themes, matching diagnostics/warnings)
- **Editor highlights** are drawn clipped to each visible editor's text area rect using `editor.view.char_range_rects(editor.doc.model(), range)`:
  - `underline`: 2 px line beneath each covered row segment.
  - `background`: soft translucent tint (`tone.faded(0.20)`) over each covered row segment.
  - `box`: 2 px border around the union bounding box of the visible segments, subtle tint (`tone.faded(0.08)`), and optional label tag.
- **Marks** are drawn in a hit-transparent full-window overlay layer above all panels (`absolute(0, 0).w_full().h_full().hit_transparent()`):
  - 2 px frame in the tone color, subtle translucent tint (`tone.faded(0.08)`), and a high-contrast label chip carrying `<agent>: <label>` (or `<agent>`) positioned cleanly inside the window.
- **Off-screen handling**:
  - When a target is not visible in the current frame (hidden panel, inactive tab, scrolled-out text range, collapsed/scrolled tree row, closed file), its overlay box is hidden.
  - The agent's panel displays an **`off screen`** chip next to that mark (showing the agent name, label, and target) so the user knows the mark exists without cluttering unrelated views. Clicking the chip reveals the target where possible (opens the file/line or shows the panel).

#### Accessibility
- Every visible mark emits a hit-transparent `Role::Note` node at the target's bounds with a descriptive label (e.g. `"Agent mark by fix-totals: Check loop bound on src/main.rs lines 10-12"` or `"Agent mark by fix-totals: Inspect output on panel Terminal"`).
- Every active mark and highlight (visible or off-screen) is also listed in the Agents panel's presentation strip with accessible labels and state (`visible` / `off screen`), plus keyboard-reachable **Follow agent** and **Dismiss marks** buttons.

---

### 1.5 Security Model (Phase 1)

1. **Loopback-only MCP with per-session secret**: The MCP listener binds strictly to `127.0.0.1:0`. Each agent session receives a fresh 128-bit random hex token embedded in `/mcp/<token>`. Requests with an unknown token return `404 Not Found`.
2. **Display-only invariant**: Presentation tools cannot mutate files, invoke shell commands, modify git state (except reading `git show` for diffs), or change Taco settings.
3. **Path and ref containment**: Every file path is normalized with `relative_to_worktree` against the session's worktree and then the editor's workspace; traversal (`..`), absolute paths outside both, and `.git/...` are rejected. A worktree file sent to the device or read for the agent is checked again after symbolic links are followed, so a link cannot hand out a file from elsewhere on the node. Git `base` refs starting with `-` or containing whitespace/control characters are rejected.
4. **Resource bounds**: Queue length per agent, active marks/highlights per agent (max 64), label length (max 200 chars), and diff payload size (`EditPreview::LIMIT` = 64 KiB per side) are bounded so a misbehaving agent cannot exhaust memory or freeze rendering.
5. **Group authentication**: `PresentSync` travels exclusively over `taco/agents/1` (iroh QUIC/TLS authenticated against the members of the group: the member list signed with the recovery key and the `Add` entries signed by members). Devices removed with the recovery code and devices outside the group cannot fetch or inject presentation state.

---

## 2. Phase 2: Embedded Web / Video Panel (Implemented)

Phase 2 extends agent presentation so an agent can propose a web page or video (for example, a technical talk on YouTube, a specification page, or a live preview) for the user to inspect alongside code before making a decision.

### 2.1 User Experience, Consent Flow & `agents.open_pages` Setting

A new MCP tool `taco_propose_url { url, title?, reason? }` (exposed on the node's per-session loopback MCP server and natively in `taco-agent`) queues a `PresentCommand::ProposeUrl` over the existing versioned `taco/agents/1` `PresentSync` wire protocol (appended to `PresentCommand` to preserve `postcard` discriminant order).

Whether a proposed page opens automatically or waits for a click is controlled **on each device** by the `agents.open_pages` setting (`crates/taco-app/src/settings.rs`, **Settings → Open agent pages**, and the command palette):

```toml
[agents]
open_pages = "ask"   # "ask" (default), "auto", or "never"
```

| Value | Behaviour on the device |
|---|---|
| `ask` *(default)* | Queues a proposal card in the agent's chat showing the agent's name, optional title/reason, the full parsed URL (scheme and host highlighted), and **Open** / **Dismiss** buttons. `Panel::Web` opens and navigates only after the user clicks **Open**. |
| `auto` | Opens `Panel::Web` and navigates to the validated URL immediately; the proposal card still appears in the agent's chat as a record with **Close** and **Open in external browser**. Autoplay remains **off**. |
| `never` | Never embeds web content or opens a native webview. Proposal cards show the full URL with **Open in external browser** (and **Dismiss**) only. |

Security guard on settings layers: a repository's `.taco/settings.toml` (project layer) can restrict `agents.open_pages` (e.g. to `never`), but **cannot** escalate it to `auto` — only `machine.toml` or `group.toml` may enable `auto`.

Whatever the setting:
- The node only queues proposals; the device decides whether and how to open them.
- `Panel::Web` is a normal panel in the dock, rail, View → Panels menu, and phone layout, with Taco's own unforgeable chrome bar outside web content: **Back**, **Reload**, read-only **Web address** bar (updating on redirects/navigation), **Open in external browser**, and **Close**.
- Only `http://` and `https://` URLs with a non-empty host and no embedded credentials (`user:pass@`) or control characters are accepted (validated on both node and device).

### 2.2 Platform Webview Architecture

`taco-app` stays platform-free by talking to five methods on `taco_platform::Platform`: `has_webview`, `webview_sync`, `webview_command`, `webview_poll`, and `open_external_url` (with `HeadlessPlatform::with_webview()` providing a recording fake for headless UI tests).

| Platform | Engine | Integration Crate / Layer |
|---|---|---|
| Windows (desktop) | WebView2 (Edge Chromium runtime) | `wry` (`WebViewBuilder::build_as_child`) in `taco-platform-desktop`; external browser via `ShellExecuteW` |
| Linux (desktop) | Optional WebKitGTK (`linux-webview` feature, **OFF by default**) | Without `linux-webview`, `has_webview()` returns `false` and Linux behaves like `agents.open_pages = "never"` (external browser via `xdg-open`) |
| Android (tablet/phone) | Android `WebView` (`android.webkit.WebView`) | JNI child `View` attached to `GameActivity`'s decor view (`WebPanelHost.java`, `MainActivity.java`, `taco-platform-android/src/webview.rs`, `apps/taco/src/android_webview.rs`) |
| Browser (`apps/taco-web`) | Sandboxed `<iframe>` | Pure `web-sys` DOM host in `taco-platform-web/src/webview.rs` |

### 2.3 Compositing Over the `wgpu` Surface

Because native webviews (`WebView2`, `Android WebView`, optional `WebKitGTK`) are OS-managed child windows/views rather than textures in Taco's `wgpu` scene, they sit above the `wgpu` surface in OS z-order ("airspace" constraint):

1. **Rect synchronization**: Each frame (including a post-layout `UiShell::with_post_frame` hook), `taco-app` reads `cx.rect_of(ids::web_body())` and passes `WebViewSync { rect, scale, visible }` to `Platform::webview_sync`. Every platform adapter caches its last physical/CSS integer bounds and visibility so unchanged frames do zero OS/DOM/JNI work. On Android, every JNI call runs inside `env.with_local_frame(...)` and `webview_poll` drains a Rust `Mutex` populated by JNI callbacks, avoiding per-frame local-reference leaks (PR #103).
2. **Visibility & occlusion handling**:
   - When `Panel::Web` is hidden, minimized, covered by another maximized panel, or inactive in phone mode, `visible` becomes `false` immediately.
   - Whenever any Taco overlay opens (application menus, panel `"..."` menus, agent pickers, touch edit menu, command palette, modal dialogs, or dock panel/splitter drags), `taco-app` sets `visible = false` and paints a placeholder card (`"Web view paused while <overlay> is open"` with the URL) in `ids::web_body()` so menus and dialogs are never clipped underneath the native child view.
   - On `taco-platform-web`, the `<iframe>` uses CSS `position: fixed` with `visibility: hidden; pointer-events: none` whenever occluded.
3. **Focus & accessibility**: Clicking the address bar or pressing `F6` focuses `ids::web_address_bar()` (read-only `Role::TextInput` labelled `"Web address"` with the current URL as its value).

### 2.4 Security & Privacy Boundaries

1. **Strict URL allowlist**: Only `http://` and `https://` URLs with a host and no embedded credentials (`user:pass@`) or control characters (max 2048 chars) are accepted by both `taco-agents::validate_web_url` and `taco-platform::validate_http_url`. `file://`, `javascript:`, `data:`, `blob:`, `about:`, `chrome://`, `edge://`, `intent://`, `ftp://`, `mailto:`, and custom schemes are rejected with a clear error naming the rejected scheme. Navigation callbacks (`with_navigation_handler` in `wry`, `shouldOverrideUrlLoading` on Android) enforce the same check on every redirect and link click, and block popups (surfacing an inline banner with **"Open in external browser"**).
2. **Always-visible URL**: The read-only address bar lives in Taco's own `taco-ui` toolbar above the webview, never inside web content.
3. **Zero credential/cookie sharing**:
   - **Windows (and optional Linux)**: `WebContext` uses a fresh per-session temporary directory deleted on Close/Drop, plus `with_incognito(true)`, `with_autoplay(false)`, no `ipc_handler`, and no `initialization_script`.
   - **Android**: `CookieManager.setAcceptCookie(false)` and third-party cookies disabled, `LOAD_NO_CACHE`, file/content URL access disabled, no `addJavascriptInterface`, and history/cache/cookies/web-storage wiped on Close.
   - **Browser (`apps/taco-web`)**: `<iframe sandbox="allow-scripts allow-same-origin allow-presentation" referrerpolicy="no-referrer" allow="fullscreen">` with no `postMessage` listener in Taco.
4. **Media playback (YouTube and video platforms)**:
   - On native platforms, page URLs (including YouTube `/watch?v=...`) load as-is with autoplay disabled (`with_autoplay(false)` on `wry`, `setMediaPlaybackRequiresUserGesture(true)` on Android).
   - On the web build only, `taco_platform::web_iframe_url` converts YouTube `watch`, `youtu.be`, `shorts`, and `embed` URLs to `https://www.youtube-nocookie.com/embed/<id>?autoplay=0` (preserving `t`/`start`) so they play in a sandboxed `<iframe>` without autoplay even under `auto`.

### 2.5 Differences from Original Design & Licences

- **User-configurable opening (`agents.open_pages`)**: Original §2.1 fixed consent to always require a click. Per owner's decision, this is now a per-device setting (`ask` default, `auto`, `never`), with autoplay kept off in all modes including `auto`.
- **Linux WebKitGTK gated OFF by default**: Because `libwebkit2gtk-4.1` is LGPL-2.1 and Taco allows permissive licences only, the Linux webview in `taco-platform-desktop` is behind the optional `linux-webview` cargo feature (OFF by default). Default Linux builds link zero GTK/WebKitGTK libraries and behave like `never` (opening proposed URLs in the external browser).
- **`deny.toml` scoped exceptions for unused `wry` targets**: `wry` itself is `Apache-2.0 OR MIT` and its Windows dependencies (`webview2-com`, `windows`, `dunce`, etc.) are all MIT/Apache-2.0/BSD. However, `wry` declares Android-only (`kuchikiki` → `cssparser`/`selectors`) and Linux/Apple-only (`dirs` → `option-ext`) MPL-2.0 transitive dependencies that Taco never compiles on default builds; `deny.toml` adds scoped crate exceptions for those five unused-target crates so `cargo deny check` passes without allowing MPL-2.0 globally.

---

## 3. Phase 3: Full UI Control, Settings, Editor Editing & Policy Classification

Phase 3 extends the existing per-session `taco-present` MCP server so an agent session can perform every UI and editing action the person at the keyboard can perform — without pixel guessing, using Taco's own command table, settings schema, editor buffers (with full Undo), and Explorer file operations.

### 3.1 Generic MCP Tool Surface

All tools live on the same per-session loopback HTTP MCP server (`http://127.0.0.1:<port>/mcp/<token>`) and follow the `taco_*` naming convention so they never collide with an agent's own filesystem/shell tools (such as `taco-agent`'s `edit_file` or `run_command`). Every tool uses small, stable symbolic IDs and never accepts or returns pixel coordinates.

#### Read-Only Inspection Tools (never prompt for approval)

| Tool | Arguments | Purpose |
|---|---|---|
| `taco_ui_state` | `{}` | Enriched structured snapshot of the current UI: `workspace_root` (absolute path of the editor's open workspace), `panels` (id, title, visible, docked side, maximized), `editor_groups` and `tabs` (path, title, kind, dirty, pinned, active, `changed_by_agent`, logical `line_count`), active `theme` (id, name, dark, high_contrast) and `layout` (mode, maximized panel, symbolic split tree), `focused` element, `open_dialogs`, `settings_overrides` (only settings differing from default), active `ui_control` mode, plus Phase 1 fields (`editors`, `visible_panels`, `elements`, `off_screen_ids`). |
| `taco_read_buffer` | `{ path, start_line?, end_line? }` | A path in the session's worktree is read on the node from the worktree (`target: "session_worktree"`, no device needed). An absolute path in the editor's workspace reads the current live in-memory buffer text (including unsaved agent or user edits) if `path` is open in the editor, or the file from the editor's open workspace on disk if not open, with optional 1-based inclusive line slicing. Without `start_line`/`end_line`, caps output to **200 lines** and returns `total_lines` plus a `note` explaining how to request subsequent ranges. Returns `absolute_path`, `target: "editor_workspace"`, `open_in_editor`, `dirty`, `changed_by_agent`, logical `total_lines`, and `text`. Works even when `agents.ui_control = "never"`. |
| `taco_list_commands` | `{ query?, category? }` | Lists every command registered in Taco's command palette (`id`, `title`, `category`, `args` schema, live `enabled` boolean, and `destructive` boolean). Adding a new command to `crates/taco-app/src/commands.rs` automatically exposes it to agents. |
| `taco_get_setting` | `{ key? }` | Reads one setting (value, default, whether it differs from default, origin layer, type, sensitivity) or all known settings when `key` is omitted. |
| `taco_ui_events` | `{ since?, limit? }` | Returns recent user actions recorded on the device (file opened/saved/closed, command run, panel toggled, theme/setting changed) so the agent can follow what the person at the keyboard does. |

#### Display-Only Presentation Tools (Phase 1 & 2, never prompt in the ACP inbox)

| Tool | Arguments | Policy |
|---|---|---|
| `taco_read_buffer` | `{ path, start_line?, end_line? }` | Display-only / read-only; no approval, works under `agents.ui_control = "never"`. |
| `taco_open_file` | `{ path, line?, column? }` | Display-only; no approval. |
| `taco_highlight` | `{ path, ranges, style, tone, label? }` | Display-only; no approval. |
| `taco_mark` | `{ target, tone?, label? }` | Display-only; no approval. |
| `taco_show_diff` | `{ path, base?, old_text?, new_text? }` | Display-only; no approval. |
| `taco_clear` | `{ id? }` | Display-only; no approval. |
| `taco_propose_url` | `{ url, title?, reason? }` | Governed solely by `agents.open_pages` (`ask` / `auto` / `never`) on the device; never goes through the ACP approvals inbox. |

#### State-Changing UI Control & Editor Editing Tools

| Tool | Arguments | Purpose |
|---|---|---|
| `taco_run_command` | `{ id, args? }` | Executes any palette command through the exact same `App::run_command_with_args` code path as the user (same undo, layout persistence, and status messages). Covers panels (`panel.show`, `panel.hide`, `panel.toggle`, `panel.move`, `panel.maximize`, per-panel `view.show_*`/`view.hide_*`), layout presets (`view.layout_preset`, `view.layout_*`), splits, closing/pinning tabs, themes (`theme.set`, `theme.<id>`), toggles, undo/redo, and explorer actions. |
| `taco_set_setting` | `{ key, value, layer? }` | Sets a setting in `machine` (default), `group`, or `project` settings, validated against the same schema (`Settings::from_table` / `SETTING_SPECS`) used by the settings UI. |
| `taco_edit_file` | `{ path, edits: [{ range? \| old_text?, new_text }] }` | Edits a file in **the editor's open workspace (not the agent's git worktree)** directly through the open `RustacoEditor` buffer (opening the tab if not open yet) as a single atomic, undoable edit transaction (`Ctrl+Z` / `editor.undo` reverts it). Supports strict 1-based `TextRange` edits (including clean EOF append at `line_count + 1`) and exact non-empty `old_text` replacement. The buffer stays **unsaved and exempt from `auto_save`** until the user saves or the agent calls `taco_save_file`, and the tab displays an agent marker and tooltip (`"Changed by <agent>, not saved"`). |
| `taco_save_file` | `{ path? }` | Saves the named open buffer (or the active buffer when `path` is omitted) to disk in **the editor's open workspace (not the agent's git worktree)** via the same code path as `Ctrl+S`, clearing `changed_by_agent`. Returns an error, and leaves the text unsaved in the editor, when the file was changed or deleted outside the editor, or when the write fails. `file.save`, `file.save_all` and `file.close` through `taco_run_command` follow the same rule: an agent cannot overwrite a changed file or discard unsaved text by calling twice. |
| `taco_create_file` | `{ path, content? }` | Creates a new file in **the editor's open workspace (not the agent's git worktree)**, rescans Explorer, and opens it in an editor tab. Refuses to overwrite an existing file. |
| `taco_rename_path` | `{ from, to }` | Renames a file or folder in **the editor's open workspace (not the agent's git worktree)**, updates open tabs, and rescans Explorer (same code path as Explorer Rename). |
| `taco_delete_path` | `{ path }` | Deletes a file or folder in **the editor's open workspace (not the agent's git worktree)** through the same system-trash / permanent-delete logic and tab marking as Explorer Delete. **Always destructive.** |

All file paths are validated on both node and device (`..`, absolute paths outside the workspace, and `.git/...` are rejected). The editing tools take paths relative to the editor's workspace or absolute inside it, and refuse a path in the session's worktree. Every file-tool response includes `absolute_path`, `target: "editor_workspace"`, and an explicit `scope_note` so an agent running in a separate git worktree never confuses the editor's open workspace with its own worktree (use `taco_read_buffer` to inspect unsaved or saved editor buffers). Line counts across `taco_ui_state`, `taco_edit_file`, and `taco_read_buffer` report logical lines (matching `wc -l`, excluding a trailing newline's empty sentinel line).

### 3.2 Request–Reply Wire Flow (`agent -> node -> device -> node -> agent`)

Presentation commands in Phases 1–2 were one-way (fire-and-forget). UI control actions need synchronous feedback (validation results, rejection by the user, or `agents.ui_control = "never"` errors):

1. `PresentCommand::UiAction { id, action }` and `PresentCommand::WithdrawUiAction { id }` are appended to `PresentCommand` (preserving `postcard` discriminant order).
2. `PresentHub::call_tool` validates arguments and paths on the node, checks whether a device is connected and whether `ui.ui_control == Never`, enqueues `PresentCommand::UiAction`, and waits until answered, cancelled (`AgentRequest::Cancel`, MCP `notifications/cancelled`, TCP client disconnect, or session stop), or the 10-minute safety limit (`DEFAULT_ACTION_TIMEOUT = 600s`). If a call ends without a device reply, the node immediately enqueues `PresentCommand::WithdrawUiAction { id }` so the device removes the pending approval card from the chat and records the ID as withdrawn so it can never execute later.
3. On the device, `App` receives `UiAction` in `PresentSync`, evaluates `agents.ui_control` + per-session consent + destructive classification, either executes immediately or queues a compact inline approval card in the agent's chat, and returns a `UiActionReply { id, ok, summary, data }` on the next `PresentSync` poll (triggering an immediate poll upon completion or user click).
4. Every executed action appends a timestamped line inline in chronological order in the agent's chat stream (e.g., `UI: Closed panel Terminal`, `UI: Edited src/main.rs (1 edit, unsaved, undoable)`), interleaved right between the messages and tool lines where it occurred. Undoing back to the saved disk text clears `dirty` and `changed_by_agent` for both agent and human edits.

### 3.3 Permissions (`agents.ui_control`) & Destructive Guard

Controlled per device by `agents.ui_control` in `machine.toml` / `group.toml` (**Settings → Agent UI control** and command palette):

```toml
[agents]
ui_control = "ask"   # "ask" (default), "auto", or "never"
```

| Value | Non-destructive UI control calls | Destructive calls |
|---|---|---|
| `ask` *(default)* | Shows a compact inline approval card in the agent's chat and updates the approvals badge: `"Agent wants to: <action>"` with **Allow once**, **Allow for this session**, and **Reject**. | Shows a destructive approval card with **Allow once** and **Reject** only (no session-wide allow). |
| `auto` | Executes immediately through the user's code path and logs a short action line in the chat. | **Still asks** with **Allow once** and **Reject** only. |
| `never` | Refused immediately with a clear error naming `agents.ui_control = "never"`. | Refused immediately with a clear error. |

Security boundaries:
- **No project escalation**: Like `agents.open_pages`, `.taco/settings.toml` (`Layer::Project`) may restrict `agents.ui_control` to `never` or `ask`, but **cannot** escalate it to `auto`.
- **Destructive classification** (always asks under `ask` and `auto`; never covered by "Allow for this session"):
  - `taco_delete_path` and `file.delete`
  - Security- or group-affecting settings (`terminal.shell`, `lsp.rust`, `session.*`, `network.relay`, `updates.*`, `agents.open_pages`, `agents.ui_control`) and any write to `layer = "group"`
  - Commands that quit Taco, leave/modify the group or session (`group.leave`, `device.*`, `session.*`), remove workspace folders (`folder.remove`), modify update/agent consent settings, or spawn/run external processes (`terminal.new`, `terminal.remote`, `task.build`, `tests.run_*`).

### 3.4 Node-Side ACP Policy Classification for `taco-present` MCP Tools

When an external ACP agent (such as Claude Code via `@agentclientprotocol/claude-agent-acp`) invokes a tool on the `taco-present` MCP server, the adapter may send an ACP `session/request_permission` request to the node before calling the HTTP MCP endpoint.

To prevent read-only/display-only presentation calls from flooding the approvals inbox and to prevent state-changing UI control calls from double-prompting:

- **Where classification lives**: `crates/taco-agents/src/present.rs` defines `PresentToolClass` and `classify_present_mcp_tool(title, meta_tool_name)`, and `Inbox::submit` in `crates/taco-agents/src/inbox.rs` enforces it as the node's built-in policy for the `taco-present` server.
- **Classification table**:
  - `ReadOnly` (`taco_ui_state`, `taco_list_commands`, `taco_get_setting`, `taco_ui_events`) → auto-allowed by node policy (never enters the approvals inbox).
  - `DisplayOnly` (`taco_read_buffer`, `taco_open_file`, `taco_highlight`, `taco_mark`, `taco_show_diff`, `taco_clear`) → auto-allowed by node policy (changes nothing on disk or settings).
  - `OpenPage` (`taco_propose_url`) → auto-allowed past the ACP inbox so consent is governed solely by `agents.open_pages` on the device.
  - `UiControl` / `DestructiveUiControl` (`taco_run_command`, `taco_set_setting`, `taco_edit_file`, `taco_save_file`, `taco_create_file`, `taco_rename_path`, `taco_delete_path`) → auto-allowed past the generic ACP inbox so consent is governed solely by `agents.ui_control` and the destructive guard on the device (one clear `"Agent wants to: ..."` approval instead of two).
- **Anti-spoofing & project-policy precedence**:
  - Classification matches **only** when `tool.kind == ToolKind::Other`, `paths` and `edits` are empty, `outside_worktree == false`, and the exact MCP tool identifier (from `_meta.claudeCode.toolName` or exact `mcp__taco-present__<tool>` / `taco-present:<tool>` / `<tool>` title) is one of the registered `taco-present` tools.
  - An explicit `Verdict::Deny` rule in `.taco/policy.toml` always wins over the built-in auto-allow.
  - Auto-allow always selects `AllowOnce` (never `AllowAlways`) and records `ResolvedBy::Policy(None)` in the inbox audit trail.

### 3.5 Long-Line Diff View (`taco_show_diff`, Review & Saved/Git Diffs)

To keep changes at the end of long lines (such as Markdown table rows) clearly visible in both `taco_show_diff` and Review:

- **Word-level highlighting**: Changed spans inside paired modified lines are expanded to word boundaries so whole changed tokens/words are highlighted in strong theme tones (`t.note.faded(0.42)` on removed lines, `t.cue.faded(0.42)` on added lines) rather than fragmented single characters.
- **Soft wrapping by default (with toggle)**: Long diff lines wrap into visual continuation rows (`↪`) fitted to the viewport width in both Unified and Split modes, preserving syntax colours and word-level highlights on every wrapped segment. A **"Wrap"** toggle in the diff header lets users switch to unwrapped mode; when unwrapped, rows automatically shift horizontally to keep the first changed word in view.
- **Changed-fragment preview in "Changes"**: Each hunk item in the left **"Changes"** list previews a window centered around the changed fragment (with `…` when offset from column 1) instead of truncating at the unchanged start of the line. Short lines whose change lies near the start continue to show the line from column 1.

