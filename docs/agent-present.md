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
