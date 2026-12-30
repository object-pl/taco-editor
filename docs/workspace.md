# Workspaces and files

Taco opens one or more folders as a workspace, manages files and folders inside the workspace from the Explorer, menus and command palette, and displays images and binary files without showing raw byte garbage.

## Multi-folder workspaces

- **Single-folder workspace (unchanged):** when a workspace has one folder, the Explorer tree shows its entries directly at the top level (`src`, `Cargo.toml`, `README.md`) and buffer/node ids stay relative to that folder (`src/main.rs`).
- **Multi-folder workspace (2+ folders):** each folder becomes a root node in the Explorer tree in the order it was added (expanded on open/add). When two folders share the same base name, the later root is disambiguated (`app`, `app (2)`). Node and buffer ids carry the root key as prefix (`alpha/src/main.rs`, `beta/notes.md`).
- **Adding and removing:** `File: Add folder to workspace...` and `File: Remove folder from workspace` are available from the File menu, the command palette, the Explorer header `"…"` menu, and (for removal) the root folder's context menu in the Explorer tree. Removing a folder from the workspace **never deletes anything on disk**; if open files in that folder have unsaved changes, removal refuses with a message until they are saved or closed.
- **Persistence:** the active workspace's folders are saved in `state.toml` next to `machine.toml` alongside `recent`:
  ```toml
  recent = ["/work/alpha", "/work/beta"]
  workspace = ["/work/alpha", "/work/beta"]
  ```
  Starting Taco without path arguments restores all still-existing folders of `workspace` into one workspace; older `state.toml` files without `workspace` fall back to the newest `recent` folder as before.

### Which folder each feature uses in a multi-folder workspace

| Feature | Multi-folder behaviour | Single-folder behaviour |
|---|---|---|
| Explorer tree | All roots (each folder is a root node, in added order) | Unchanged (flat top-level entries) |
| Go to file (`Ctrl+P`) | All roots | Unchanged |
| Search in files (`Ctrl+Shift+F`) | All roots (through `MultiWorkspace`) | Unchanged |
| File watcher | All local roots watched simultaneously | Unchanged |
| New file / New folder / Rename / Delete | Folder of the selected/context-clicked node (falling back to active file's folder, then primary root) | Unchanged |
| Terminal | Active file's root folder (falling back to primary root) | Unchanged |
| Source control (Git changes) & Diff | Active file's root folder (falling back to primary root) | Unchanged |
| Tasks & Test explorer | Active file's root folder (falling back to primary root) for reading `.taco/tasks.toml` and `Cargo.toml` and running tasks, with that folder's key shown in the Tasks header; test discovery scans all roots and refreshes when folders are added or removed, while Rerun failed and Run selected start each folder's tests in its own folder with that folder's `[tests]` settings and `Cargo.toml` | Unchanged |
| Project settings (`.taco/settings.toml`) | Primary (first) root | Unchanged |
| Language server (LSP) | Primary (first) root (translating primary-root buffer ids to and from `file://` URIs) | Unchanged |
| Session (git handover) | Primary (first) root (one git repository per session, see `docs/spec.md` §6) | Unchanged |
| Agents panel | Uses node-advertised repositories from the group; unchanged | Unchanged |

## Creating, renaming and deleting files and folders

- **Commands:** `File: New file...` (`Ctrl+N`), `File: New folder...`, `File: Rename...` (`F2`; in the text of a file a language server works on, `F2` renames the symbol under the caret), and `File: Delete...` are in the File menu, the command palette, the Explorer context menu (right-click, `Shift+F10`/`Alt+Enter`, or touch long-press), and the Explorer header `"…"` button.
- **New file:** accepts any name and extension (including nested paths such as `docs/notes.md`), offers simple starter templates (`Empty` by default, plus `Markdown`, `JSON`, `Rust`, `HTML`, `CSS`), writes the file, and opens it in the editor with syntax highlighting and editing rules chosen from its extension.
- **Rename:** updates all open text, image and binary tabs for the renamed file (or files inside a renamed folder) so they stay open under their new paths, recomputing syntax language when a file's extension changes.
- **Delete:** always asks for confirmation. Where the platform provides a system trash/recycle bin (Windows, Linux, macOS via the MIT-licensed `trash` crate), files and folders are moved to the trash. Where no system trash is available (Android, web), the confirmation dialog warns explicitly that deletion is permanent and cannot be undone. Open tabs for deleted files stay open with `(deleted)` in the tab title and an inline banner offering **Save to recreate** (for text buffers) or **Close tab**.

## Non-text files (images and binaries)

- **Binary detection:** content-based — a file with a NUL byte (`0x00`) in its first 8 KiB, or bytes that are not valid UTF-8, is treated as binary regardless of extension.
- **Images:** PNG, JPEG, GIF and WebP files (detected by magic bytes or extension) are decoded via the pure-Rust `image` crate (MIT OR Apache-2.0) and shown in a centred, aspect-ratio-preserving image view with format, pixel dimensions, byte size, and **Open with system app**. Oversized images are scaled within the 2048 px GPU atlas budget while displaying their original pixel dimensions. SVG files stay as UTF-8 text in the code editor.
- **Other binaries:** open as a tab displaying `Binary file, N bytes` with an **Open with system app** button (`ShellExecuteW` on Windows, `xdg-open` on Linux, `open` on macOS).

## Touch, phone and Android

- Every Explorer action is reachable without a right click via the Explorer header `"…"` button (`Explorer actions`) and by long-pressing (`>= 500 ms`) any Explorer row.
- File dialogs clamp their width to narrow phone viewports (`modal_width`) and wrap template buttons across two compact rows so nothing overflows on 412 px screens.
- On Android, `Add folder to workspace...` uses the existing `Platform::folder_roots()` browser (`external_data_path()` and `/sdcard` when readable) with **no new Android permissions**.
