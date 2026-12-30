# Taco in the browser

The web build of Taco is `apps/taco-web`: `taco-app` compiled to `wasm32-unknown-unknown`, drawn on
a canvas by `taco-platform-web`, and a client of a session that a node holds (spec 6.4, roadmap
phase 9, decision D5). The page has no files, no programs and no git. The node holds the working
tree, runs the language server and the tasks; the page shows the editor and sends edits.

Screenshots of the flow, with fake data: `docs/img/web-firefox.png` and `web-chrome.png` (headless, the problems
panel after rust-analyzer on the node reported an error) and `web-tablet.png` (Chrome on the tablet over the LAN,
after a file was opened by touch, typed into and saved).

## How a page reaches a node

The page is a device of the node's group. It reaches the node over iroh, through a relay, because a
page cannot send UDP: iroh 1.5 builds for `wasm32-unknown-unknown` (the endpoint speaks QUIC inside a
WebSocket to the relay, and the relay passes the packets on), so the same services and the same
signed requests as for every other device apply, and no WebSocket bridge on the node was needed.
What the browser build of iroh needs: the `tls-ring` feature (the QUIC handshake is still ring),
which builds C and assembly for wasm32 and therefore needs a clang that targets it.

| Service | What the page uses it for |
|---|---|
| `taco/pair/1` | joining the group once, with a one-time code |
| `taco/workspace/1` | `Info`, `Snapshot` (the whole text tree in one answer) and `Write`; reads and listings come from memory |
| `taco/lsp/1` | rust-analyzer on the node: `Open`, `Send` and `Poll` as for the desktop client |

The `Workspace` trait is synchronous and a page cannot wait for the network, so the page keeps the
tree in memory (`taco_net::MirrorWorkspace`): one `Snapshot` request at the start (text files up to
512 KiB each and 12 MiB in all; `.git`, `target` and `node_modules` are left out; binary and larger
files are listed and refuse to open), writes land in memory at once and go to the node in the
background, oldest first, and a write that fails stays queued and is tried again every two seconds.
Changes made on the node after the page loaded are not seen until the page is reloaded.

The language server cannot use `rustaco_lsp::LspClient` in a page, which reads the server on a thread.
`apps/taco-web/src/lsp.rs` runs the same protocol without threads (`rustaco_lsp::Session` builds and
decodes the messages, an async pump carries bytes to the node). Open Rust buffers are kept in sync
with `didOpen` and `didChange`, and the diagnostics the server publishes fill the problems list.
Hover, completion and go to definition are not wired in the page yet; the `Session` has them.

## Pairing and keys

The first visit shows a form for a pairing code. Start the node with `--web-pair-secs N` and it writes
a code that works N seconds to `pair.code` in its group directory (a new code after each join; the
code is not served over HTTP). The page makes a device key with `crypto.getRandomValues`, signs a join
request with it and gets the group state, with an `Add` of the browser that the node signed with its
device key. The grant carries no secret of the group. The page keeps the device key, the group state
and the node's address in `localStorage` (`taco.device`, `taco.group-state`, `taco.node`); a
`taco.group-key` left by a version before round ten is deleted at the next pairing. The device key is
never sent anywhere, and every request after pairing is authenticated by it at the transport. A link
`https://node.example/?code=taco-pair:1:...` pairs without typing and removes the code from the address
bar. The browser joins as a member marked as a browser: it pairs no other device and takes no recovery
code, so its Group panel has no remove button. Removing the browser's device from the group ("Remove
{name} from group..." in the Group panel of the app, for example "Remove browser from group...", or
`taco-node group remove NAME|ID` on a node) takes the recovery code, closes its connection and refuses
its key from then on.
Clearing the site data in the browser forgets the key, and the page asks for a new code.

## Serving it

```
scripts/build-web.sh                       # writes web/dist
taco-node run --group-dir G --relay URL \
    --web-workspace demo=/path/to/project \
    --web-listen 0.0.0.0:8099 --web-assets web/dist \
    --web-pair-secs 3600
```

The node serves `web/dist` over plain HTTP with a small static server (GET only, no hidden files, no
path outside the folder). `--web-workspace PROJECT=DIR` is the session's working tree and, for a
language server of that project, its working directory. `--relay` is `public` (the default, the relays
of the iroh project), `none`, or the URL of a relay of your own.

On a LAN: a relay such as `iroh-relay --dev` (plain HTTP on port 3340, `scripts/web-session.sh` starts
one with a config that binds all interfaces), the node with `--relay http://LAN-ADDRESS:3340`, and the
page at `http://LAN-ADDRESS:8099/`. A page served over plain HTTP from a LAN address is not a secure
context: WebGPU, `navigator.clipboard` and service workers are not available there, WebGL2 and the
keyboard clipboard events are. Taco falls back to WebGL2 by itself.

From outside the LAN, two parts need a public name and TLS:

1. The bundle: put the node's `--web-listen` port behind a reverse proxy (Caddy, nginx) that holds the
   certificate. The page then is a secure context and WebGPU and the clipboard API work. The proxy only
   forwards GET requests for static files; nothing about the group goes through it.
2. The relay: the public relays of the iroh project work with `--relay public` and are TLS already,
   under their limits. A company that handles client code runs a relay of its own (`iroh-relay`, one
   binary, with its ACME or certificate settings) on a name of its own and gives the node
   `--relay https://relay.example.net/`. The pairing code carries that URL, so the page needs no
   configuration.

Checked from outside the LAN on 2026-12-02 (`scripts/internet-check.sh browser`, evidence in `docs/internet-check/`): a node on a
VPS, reached over the internet, with `--web-workspace` and `--web-pair-secs` and no port opened for it on the VPS, the bundle served from `127.0.0.1` on the laptop, and headless Chromium there as the client. The page
paired with the code, reached the node through the public relay of the iroh project (`wss`), opened `src/main.rs`, typed into it,
saved (the file on the VPS had the text) and showed the two problems rust-analyzer on the VPS reported. The node needed
`group.key` in its group directory to pair a browser, since joining added a device to the signed list; that check ran
before round ten, and a node now pairs a browser with an `Add` signed by its device key. Headless Firefox needs a
display for WebGL and the laptop had none, so only Chromium ran. The company relay (`docs/relay.md`) is not exposed yet; the
page's behaviour with it is the same code path (a relay URL in the code) and was not run.

A device of the group, the browser included, can read and write every file of the served directory; the snapshot leaves out
only `.git`, `target` and `node_modules`. Serve a project folder, not a home directory. The language servers a page may start
are the node's allowlist (`rust-analyzer` unless the owner lists more).

Everything on the wire between page and node is end to end encrypted by QUIC; the relay sees the
endpoint ids and the size of the packets.

## Building

`scripts/build-web.sh` builds the `web` profile (size-optimised, thin LTO), runs `wasm-bindgen`
(0.2.130, the version the crate pins) and copies `web/index.html` and the fonts into `web/dist`. It needs
the `wasm32-unknown-unknown` target and a clang that can target wasm32 (`CC_wasm32_unknown_unknown`, or
`clang` on the `PATH`, or an LLVM unpacked in `~/tools`). `RUSTFLAGS` must carry
`--cfg getrandom_backend="wasm_js"`; the script adds it, and `.cargo/config.toml` has it for plain
`cargo check --target wasm32-unknown-unknown`. The CI job `web` builds the bundle and keeps it as an
artifact.

The tree-sitter grammars are C code and are left out of the web build (`taco-app` without its default
feature `grammars`): files open without colours or folds, and the editing rules (indent after a brace) work.
Tried on 2026-12-01 and not finished: the clang is there, but the libc subset that `tree-sitter-language` 0.1.9
ships for wasm32 collides with ring when it is given to every C build through `CFLAGS_wasm32_unknown_unknown`
(its `stdint.h` replaces clang's and ring loses `UINT32_C`), and with a `stdint.h` of clang's plus `size_t` the
grammars compile up to `tree-sitter-css 0.25`, whose build script pulls in
`wasm/unsupported/tree-sitter-0.26/stdio.c` of that crate and stops with "tree-sitter 0.26 is incompatible with this
version of tree-sitter-language". Rustaco's own web build (`scripts/wasm-env.sh`) builds one grammar crate at a time
with its own lock; Taco would need the grammar crates and `tree-sitter-language` at matching versions, or a build
of the grammars to separate wasm modules as Rustaco does.

## Fonts

IBM Plex Sans (variable) and IBM Plex Mono are fetched from `fonts/` next to the bundle before the
first frame; Phosphor Thin is inside the module. Without them the browser would draw with whatever the
text system finds, which on a browser is nothing. The fonts are SIL OFL 1.1 (`assets/fonts/README.md`).

## Accessibility

AccessKit has no web adapter, so `taco-platform-web` keeps a hidden DOM tree with the roles, labels,
values and states of the accessibility tree (`aria.rs`), updated from every frame's `TreeUpdate`: a
click or focus request from a screen reader on an element goes back to the app as an `Accessibility`
event. The tree is outside the view but not `display: none`, so a screen reader reads it. The same
tree is what the browser tests read (`data-role` is the AccessKit role, `data-bounds` the box in physical
pixels). Not done: moving the DOM focus to the mirrored element of the app's focus (the page keeps the
focus on its own input and sets `aria-activedescendant` on the mirror), and the manual test with NVDA,
Narrator and TalkBack that phase 10 lists.

## Known limits

- The module is 17 MB, 5 MB gzipped; the node's static server sends it as it is, so a reverse proxy in front of it
  should compress (and cache) it.
- No terminal, no file watcher, no local tasks: the browser has no PTY (a task on a node is the way, and
  it is not wired into the page yet).
- No syntax colours and no folds (see above).
- The tree is a copy: files changed on the node while the page is open are not shown until a reload,
  and a file larger than 512 KiB is not editable.
- Language server: diagnostics only.
- The paste menu command needs `navigator.clipboard.readText`, which is not wired; Ctrl+V and the
  browser's own paste work.
- Every start fetches the whole snapshot; a very large project needs lazy loading.
