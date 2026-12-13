# Developing Taco in Taco

This page describes the setup used to work on this repository from Taco itself, with a Claude Code session in the Agents panel doing part of the work. It was first run on 2026-12-09 on a Windows 11 laptop and on the Linux laptop.

## What runs where

- The Taco editor and its node (the tray on Windows) on the developer's machine.
- An agent kind `claude` in the node's `machine.toml`: the ACP adapter `@agentclientprotocol/claude-agent-acp` started with Node.js, which runs the Claude Code that is installed and signed in on the same machine (see [agents.md](agents.md), section "Claude Code").
- The agent works in its own git worktree on a branch `agent/<name>`. Its commits reach the checkout only through Review, "Accept changes" and "Confirm merge into develop". The branch reaches the remote only through Review, "Push branch" and "Open pull request", each confirmed in a dialog.

## Setup on Windows

1. Install the adapter outside the repository:

   ```sh
   npm install --prefix "%LOCALAPPDATA%\Taco\acp" @agentclientprotocol/claude-agent-acp
   ```

2. Create `%APPDATA%\Taco\node\machine.toml` (the group directory of the tray, not the editor's `%APPDATA%\Taco\machine.toml`):

   ```toml
   [agents.repos]
   taco-editor = "E:/repos/taco-editor"

   [agents.kinds.claude]
   program = "node"
   args = ["C:/Users/<user>/AppData/Local/Taco/acp/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"]
   ```

3. Restart the tray. Its log (`%APPDATA%\Taco\node\node.log`) then says `hosting agents for the group`.

4. Give the agent the editor tools. Taco passes its per-session MCP server `taco-present` when the session starts and also puts its address into `TACO_PRESENT_MCP_URL`. When the organization's managed Claude Code settings set `disableSideloadFlags`, the server passed at session start is refused, and the session needs a user-scope entry that reads the variable:

   ```sh
   claude mcp add --transport http --scope user taco-present '${TACO_PRESENT_MCP_URL:-http://127.0.0.1:9/mcp/none}'
   ```

   With `allowManagedMcpServersOnly`, the managed `allowedMcpServers` also needs `{ "serverUrl": "http://127.0.0.1:*/mcp/*" }`. A `serverName` entry does not count for an HTTP server once the list has any `serverUrl` entry. The default URL in the command keeps the `/mcp/` path so that it matches the pattern when Taco is not running.

The agent loads the user's other Claude Code settings as well: MCP servers from `~/.claude.json`, `CLAUDE.md` files, and the claude.ai connectors of the signed-in account.

## Working with the session

- New session: choose the model `claude` and the machine, and type the first prompt.
- The agent can open files, highlight lines, put marks, show a diff and propose a web page in the editor. Each request appears in the chat, and requests that need consent wait in the approvals inbox.
- The agent follows the repository's `CLAUDE.md`. If its replies switch language, say which one to use in the prompt.
- Review shows the branch against `develop`. Accepting merges it into the local checkout.
- "Push branch" in Review runs `git push -u <remote> agent/<name>` on the node that hosts the session. The remote is `origin` unless the dialog picks another one. The dialog shows the remote's URL, the branch and the number of commits, and when the agent left work uncommitted it says how many files get committed first, with the message Accept uses.
- "Open pull request" appears when the node has the GitHub CLI `gh` in `PATH`, signed in with `gh auth login` there; Taco never passes it a token. It runs `gh pr create --base <base> --head agent/<name>` in the agent's worktree after the branch was pushed. The base is the branch the session started from, or the branch checked out in the repository when the session started from a commit. One commit gives the title and the description; several give the session's title and a list of the commit subjects. The URL appears as a page card in the session's chat and as "View pull request" in Review, and opens in the Web panel only on a click.
- A node older than protocol 4 does not know these requests; Review then shows no publish buttons.

## Driving Taco from outside for checks

A build with the feature `automation` and `TACO_AUTOMATION=127.0.0.1:7878` exposes the accessibility tree over a token-protected loopback endpoint (see [testing.md](testing.md), "The automation endpoint"). The example client drives it:

```sh
cargo build -p taco-editor --features automation --bin taco -p taco-automation --example ctl
TACO_AUTOMATION=127.0.0.1:7878 TACO_AUTOMATION_TOKEN=<token> "${CARGO_TARGET_DIR:-target}"/debug/taco <folder> &
TACO_AUTOMATION_ADDR=127.0.0.1:7878 TACO_AUTOMATION_TOKEN=<token> "${CARGO_TARGET_DIR:-target}"/debug/examples/ctl tree
```

In a session started from Taco, `CARGO_TARGET_DIR` points at the target directory shared by the sessions of the repository (see `docs/agents.md`, section "Shared Cargo target"), so the binaries are not in the worktree's `target`.

`ctl click TextInput "Prompt"`, `ctl type "..."`, `ctl click Button "Start session"` start a session; the chat is the value of the group "Chat with <name>" in `ctl tree`, and approvals are the buttons "Allow once" and "Reject". `ctl shot file.png` saves a screenshot. A key goes to the focused element, so focus a list first (for example `ctl click TabList "Open files"`) before `ctl key shift-f10`.

To keep such a run apart from the real group, give it its own group directory: `taco-node init` for a node (with `--recovery-code-file FILE` when its output is not a terminal, because it prints the recovery code only to a terminal), `taco-node device` and `enroll` for the editor's device, `TACO_CONFIG_DIR` pointing at a folder whose `node` subfolder holds that device's files, and a `peers.txt` with the node's address (as `scripts/agents-devices.sh setup` does).
