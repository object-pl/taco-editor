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
| `taco_open_file` | `{ path, line?, column? }` | Opens a file from the agent's repository/worktree in the active editor, moves the cursor to `(line, column)` (default `1, 1`), and scrolls it into view. |
| `taco_highlight` | `{ path, ranges: [{ start_line, end_line, start_column?, end_column? }], style: "underline" \| "background" \| "box", tone: "note" \| "cue" \| "warning", label? }` | Anchors editor decorations to text ranges in `path`. Decorations live in `rustaco-core::Decorations` so they move automatically with edits until cleared. |
| `taco_mark` | `{ target, label? }` | Draws a labeled rectangle in the overlay layer around a named place. `target` is either a text range (`{ type: "range", path, start_line, end_line, start_column?, end_column? }`) or a named UI element (`{ type: "element", kind?: "panel"\|"tab"\|"tree_item"\|"button", name }`, or a shorthand string such as `"panel:Explorer"`, `"tab:main.rs"`, `"tree:src/main.rs"`, `"button:Review changes"`). Pixel coordinates are never accepted. |
| `taco_show_diff` | `{ path, base?, old_text?, new_text? }` | Opens a read-only diff view for `path` reusing Taco's review diff widget. When `old_text` / `new_text` are omitted, the node computes the two sides from the agent's git worktree against `base` (default: merge-base of the agent's branch and the repository's checked-out branch; `"HEAD"` or any valid branch/ref is accepted). |
| `taco_clear` | `{ id? }` | Removes one highlight/mark/diff by its returned `id`, or removes all presentation items created by this agent when `id` is omitted. |

#### Return Format & Errors

Every tool returns a JSON text payload containing:

- `ids`: list of created or cleared presentation IDs (e.g. `["h-1"]`, `["m-2"]`, `["d-3"]`),
- `summary`: a short human-readable description of what is on screen (or queued for the device),
- `ui`: optional condensed view state when known.

Errors return MCP `isError: true` with an actionable message:

- Path outside the agent's worktree or inside `.git` → refused with explanation.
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
2. **Device → Node → Device (versioned poll)**: `taco-app` already polls each agent node once a second (`agents_panel.rs`). A small hook in that poll issues a versioned wire request appended to `AgentRequest`:
   - `AgentRequest::PresentSync { version: u16, agent: String, since: u64, ui: Option<UiSnapshot> }`
   - `AgentResponse::PresentSync { version: u16, commands: Vec<PresentEnvelope>, next: u64 }`
   Because `postcard` encodes enum variants by discriminant order and the new variant is appended at the end of `AgentRequest` and `AgentResponse`:
   - **Old devices** never send `PresentSync` and are unaffected by a new node.
   - **New devices talking to an old node** receive `AgentResponse::Error` for `PresentSync` and silently disable presentation polling for that node without interrupting approvals or chat.
   - **Future protocol versions** check `version` (`PRESENT_PROTOCOL_VERSION = 1`); unknown versions are ignored safely.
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
3. **Path and ref containment**: Every file path is normalized with `relative_to_worktree`; traversal (`..`), absolute paths outside the worktree, and `.git/...` are rejected. Git `base` refs starting with `-` or containing whitespace/control characters are rejected.
4. **Resource bounds**: Queue length per agent, active marks/highlights per agent (max 64), label length (max 200 chars), and diff payload size (`EditPreview::LIMIT` = 64 KiB per side) are bounded so a misbehaving agent cannot exhaust memory or freeze rendering.
5. **Group authentication**: `PresentSync` travels exclusively over `taco/agents/1` (iroh QUIC/TLS authenticated against the group's signed device list). Revoked or external devices cannot fetch or inject presentation state.

---

## 2. Phase 2: Embedded Web / Video Panel (Design Only — Not Implemented)

Phase 2 extends agent presentation so an agent can propose a web page or video (for example, a technical talk on YouTube, a specification page, or a live preview) for the user to inspect alongside code before making a decision.

### 2.1 User Experience & Consent Flow

An agent **never** opens a URL directly in the user's editor. Instead, a new MCP tool `taco_propose_url { url, title?, reason? }` queues a proposal card in the agent's chat/activity stream:

- The card displays the **agent's name**, optional title/reason, the **full parsed URL** (with scheme and host highlighted), and two explicit actions: **Open** and **Dismiss**.
- Only when the user clicks **Open** does the device open (or navigate) the Web panel (`Panel::Web`) to that URL.
- The Web panel header displays an **always-visible, unforgeable address bar** outside the webview showing the current URL (updating on redirects/navigation), along with Back, Reload, Open in external browser, and Close controls.

### 2.2 Platform Webview Architecture

| Platform | Engine | Integration Crate / Layer |
|---|---|---|
| Windows (desktop) | WebView2 (Edge Chromium runtime) | `wry` (`WebViewBuilder::build_as_child`) |
| Linux (desktop) | WebKitGTK | `wry` (`WebViewBuilder::build_as_child`) |
| Android (tablet/phone) | Android `WebView` (`android.webkit.WebView`) | `wry` / JNI child `View` attached to the `GameActivity` window decor view |
| Browser (`apps/taco-web`) | Sandboxed `<iframe>` | Thin JS/DOM host overlay in `taco-platform-web`, matching the existing ARIA mirror and hidden text-input pattern (spec §1.5) |

### 2.3 Compositing Over the `wgpu` Surface

Because native webviews (`WebView2`, `WebKitGTK`, `Android WebView`) are OS-managed child windows/views rather than textures in Taco's `wgpu` scene, they sit above the `wgpu` surface in OS z-order ("airspace" constraint):

1. **Rect synchronization**: Each frame, `taco-app` computes the inner body rectangle of `Panel::Web` via `cx.rect_of(ids::web_body())` (logical px) and hands it to `Platform::sync_webview(rect, visible)` in physical pixels (`rect * scale`). The platform adapter moves/resizes the child view only when the rect changes.
2. **Visibility & occlusion handling**:
   - When `Panel::Web` is hidden, minimized, collapsed by phone mode (another panel active), or being dragged in the dock, `visible` becomes `false` and the native child view is hidden immediately so it never floats over unrelated UI.
   - When any Taco overlay that overlaps the Web panel opens (application menus, command palette, modal dialogs, or panel drop-target overlays during dock drag), `taco-app` hides the native child view for the duration of the overlay and paints a clean placeholder card ("Web view paused while menu/dialog is open" with the URL) in the panel rect so menus and dialogs are never clipped underneath the native webview.
   - On `taco-platform-web`, the `<iframe>` is positioned with CSS `position: fixed; left/top/width/height` and `z-index` below the DOM dialog/menu layer (or `pointer-events: none; visibility: hidden` when occluded).
3. **Focus & accessibility**: Clicking the address bar or pressing `F6` moves focus cleanly between Taco's AccessKit tree and the native webview's own platform accessibility subtree.

### 2.4 Security & Privacy Boundaries

1. **Strict URL allowlist**: Only `http://` and `https://` URLs are accepted by both the node validator and the device UI. `file://`, `javascript:`, `data:`, `blob:`, `about:`, `chrome://`, `edge://`, `intent://`, and custom protocol handlers are unconditionally rejected. Navigation callbacks (`with_navigation_handler` in `wry`) enforce the same scheme check on every redirect and link click, and block `new-window` popups (or offer "Open in external browser").
2. **Always-visible URL**: The URL bar lives in Taco's own `taco-ui` header above the child webview, never inside web content, so a page cannot spoof or hide its origin.
3. **Zero credential/cookie sharing**:
   - The webview runs in an **isolated, ephemeral profile** (`WebContext` pointing to a temporary directory deleted on session close, or in-memory/incognito mode where supported).
   - It shares no cookies, localStorage, IndexedDB, HTTP cache, or OS keychain credentials with the user's system browser or with Taco's own identity/git credentials.
   - No custom IPC/JS bridge (`ipc_handler` / `initialization_script` with host capabilities) is exposed to loaded pages: web content has zero access to the workspace filesystem, nodes, or agents.
   - On the web build, the `<iframe>` uses `sandbox="allow-scripts allow-same-origin allow-presentation"` and `referrerpolicy="no-referrer"`, with no `postMessage` listener in Taco. (Note: sites that send `X-Frame-Options: DENY` or restrictive `frame-ancestors` CSP cannot load inside a browser `<iframe>`; YouTube `/embed/...` URLs are supported, and the panel offers a fallback "Open in new tab" link.)
4. **Media playback (YouTube and video platforms)**:
   - Autoplay is disabled by default unless triggered by the user clicking **Open** (user gesture).
   - Fullscreen requests from video players are handled cleanly by the platform adapter or constrained to the window with Escape to exit.

### 2.5 Licences

Taco is MIT-licensed and enforces permissive-only Rust dependencies via `deny.toml` (GPL, LGPL, and AGPL crates are forbidden):

- **`wry`**: `Apache-2.0 OR MIT` (permissive; compatible with `deny.toml`).
- **`raw-window-handle` / `winit`**: `MIT OR Apache-2.0` (already in Taco).
- **Windows (`WebView2`)**: system-installed Microsoft Edge WebView2 runtime accessed through COM (`webview2-com`, `MIT`); no copyleft code bundled.
- **Android (`WebView`)**: platform OS component accessed via JNI; no copyleft code bundled.
- **Linux (`WebKitGTK`)**: system shared library (`libwebkit2gtk-4.1`, LGPL-2.1) dynamically linked via Rust bindings (`webkit2gtk-rs`, `MIT`) only on Linux desktop builds (`#[cfg(target_os = "linux")]` behind an optional cargo feature, never linked into headless `taco-node`). Because `deny.toml` audits Rust crate licences (which are MIT/Apache-2.0) and WebKitGTK is a system library dynamically linked on the user's OS (the same model as `gtk3`/`wayland`/`alsa` on Linux desktop), no LGPL source or static library is bundled in Taco binaries. If strict zero-LGPL dynamic linking is required for a Linux distribution, the feature can be disabled at build time and URL proposals fall back to "Open in external browser".
