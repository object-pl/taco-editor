# Agents: the `[agents]` section of `machine.toml`

Taco is a generic ACP client (Agent Client Protocol, version 1 over stdio) and bundles no third-party agent
(its own is `taco-agent`, see "Taco agent"). A node hosts an agent when `machine.toml` in its group directory lists at least one repository and one agent kind.
A device names a kind and a repository; it never names a program or a path. The licence of an agent, and of
the model behind it, is the licence of whoever installs it on a machine.

```toml
[agents]
worktrees = "/home/me/taco-agents"   # optional; default is a folder `agents` next to the group directory
shared_cargo_target = true           # optional; false gives every worktree its own `target`
auto_allow_read_only = false         # optional; see "Read-only commands without asking"

[agents.repos]
demo = "/home/me/demo"               # repositories agents may work in

[agents.kinds.NAME]
program = "..."                      # started in a worktree on a branch agent/<name>
args = ["..."]
[agents.kinds.NAME.env]              # added to the environment of the program
KEY = "value"
```

Every request for permission goes to the approvals inbox first. What may happen without asking is the
project's `[agents]` policy in `.taco/policy.toml`, not the agent's own settings. The agent works in its
own git worktree; its change reaches the repository only when a device accepts the review.
A message written while the agent's turn runs waits on the node and goes to the agent when the turn ends,
one turn per message, in the order written; the chat shows it as waiting until then. Cancel turn ends the
turn too, so the first waiting message follows the cancel. A stop of the session drops the waiting messages
and says so in the chat. An older node that does not queue refuses such a message, and the text goes back
into the prompt field.
Reject with reason in a request's card rejects the request and sends the reason to the agent as a
message (`I rejected your request "<title>". Reason: <reason>`), because ACP's answer to a permission request
has no field for it. The agent reads the reason when the rejected turn ends, or at once when the rejection
ended the turn.
`scripts/agents-devices.sh` writes both entries below into a test group and runs the check of criterion 4 on
the tablet and in the Windows VM (`scripts/agents-devices.sh setup`, `AGENT=kilo scripts/agents-devices.sh android`, optional, see "Kilo CLI").

The Taco Installer (`object-pl/taco-installer`) installs Taco's own agent as the package `taco-agent` (workload "Agents") and writes the
`[agents.kinds.taco]` entry of `machine.toml` that points at it. Kilo CLI was replaced by `taco-agent` on 2026-12-03; the installer and the feed carry neither Kilo nor Node.js. Claude Code is not a package: its adapter is proprietary in part and the user installs it from npm (see "Claude Code"). What the archives hold and how they are made:
`docs/release.md`, section "Upstream packages". The installer's tests (Linux, Windows VM, tablet) found that the node reads these entries from the `machine.toml` in its group directory without any change on the Taco side.

## Read-only commands without asking

`auto_allow_read_only = true` lets the node answer a command request itself with "allow once" when the command
only reads files inside the worktree. It is off by default, and only `[agents]` of `machine.toml` switches it on.
The project's `.taco/policy.toml` (read from the repository checkout, not from the agent's worktree) can only switch
it off with `false`. A repository may come from outside, so `true` there is ignored, and the node writes one line to
its log when it starts or resumes a session of that repository: "agents: auto_allow_read_only = true in
.taco/policy.toml of `<repo>` is ignored; only machine.toml can switch it on". A project rule that denies `execute`
still wins, and the chat gets the line "read-only command allowed by agents.auto_allow_read_only".

| `machine.toml` | `.taco/policy.toml` | Result |
|---|---|---|
| `true` | unset or `true` | on |
| `true` | `false` | off |
| unset or `false` | anything | off |

```toml
# machine.toml
[agents]
auto_allow_read_only = true
```

The node reads the command from `rawInput.command` of the request. Claude Code's `Bash` tool and `taco-agent` send it;
a request without it, and Claude Code's `PowerShell` tool, always go to the inbox. The check
(`crates/taco-policy/src/readonly.rs`) is an allow list, and anything it does not recognise goes to the inbox:

- The command is one program or a pipeline joined by `|`. `;`, `&`, `&&`, `||`, a newline, `>` and `<`, `$` (variables,
  `$(...)`), backticks, parentheses, braces, unquoted glob characters (`*`, `?`, `[`) and a leading `~` or `#` send it
  to the inbox. Glob patterns therefore need quotes: `find . -name '*.rs'`.
- The programs are `ls`, `cat`, `head`, `tail`, `wc`, `pwd`, `stat`, `du`, `grep`, `rg`, `find`, `sed` and `git`, called
  by their bare name. `VAR=value ls`, `/bin/ls`, `env`, `xargs` and `sh -c` go to the inbox.
- `grep` and `rg` accept only the options on their lists. `rg --pre`, `--pre-glob`, `-z`/`--search-zip` and
  `--hostname-bin` start other programs and are not on the list.
- `find` accepts tests such as `-name`, `-path`, `-type`, `-maxdepth`, `-newer` and the actions `-print`, `-print0`,
  `-printf`, `-ls`, `-prune` and `-quit`. `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`, `-fprint*` and `-fls` go to
  the inbox.
- `sed` accepts `-n`, `-E`, `-r`, `-s`, `-z`, `-u` and scripts given with `-e` or as the first argument, built from
  addresses and the commands `p`, `=`, `d`, `q`, `l`, `n`, `y` and `s` with the flags `g`, `p`, `i`, `m` and a number.
  `-i`, `-f`, the commands `w`, `W`, `r`, `R`, `e`, `a`, `i`, `c`, labels and the `s` flags `w` and `e` go to the inbox.
- `git` accepts `status`, `log`, `show`, `diff`, `ls-files`, `rev-parse`, `blame` and `branch` in its listing form
  (without a name, or with `--list`, `--contains`, `--merged` and the like). Nothing may stand between `git` and the
  subcommand except `--no-pager`, so `git -c`, `-C`, `--git-dir` and `--work-tree` go to the inbox, and so do `--output`
  and `--ext-diff` (in any abbreviation git accepts).
- No argument may point outside the worktree: an absolute path, a drive (`C:`), `~` or a `..` component goes to the
  inbox. Neither may a file that is secret by name: `.env*`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa*` and the other
  SSH key names, `.netrc`, `.git-credentials`.
- On Windows the command may reach `cmd.exe`, which quotes differently, so a quote, a backslash, `%` or `^` sends it to
  the inbox there. Most commands with a pattern in quotes therefore still ask on Windows.

What the check cannot see: a recursive `grep -r` or `rg` inside the worktree reads every file there, including a
`.env` it finds on the way. A symbolic link inside the worktree that points outside is followed. Claude Code keeps the
working directory between commands, so after an approved `cd` elsewhere a relative path reads from there. Git runs
with the repository's own configuration, and a `diff` or `log -p` uses the textconv drivers it names. A `tail -f`
or a large `find` is still read-only, but it can run until the agent's command timeout ends it.

## What an idle node does

The list of changed files of a session comes from `git status` of its worktree. The node runs it at most once a
second for a session whose agent reported something since the last run, and once every 30 seconds for a session that
is stopped or whose agent is quiet, so a file changed by hand in such a worktree shows in the list up to 30 seconds
later. A turn's end, a stop, an accept and a push read the list at once. The thread that drives the agents sleeps
10 ms between rounds while an agent is active, 50 ms once all are quiet for two seconds and 200 ms when no agent runs.
The editor asks the nodes once a second, and every two seconds while the Agents panel is closed and no session
works, starts or waits for an approval. `apps/taco-node/tests/idle_cpu.rs` measures the node
(`cargo test --release -p taco-node-runner --test idle_cpu -- --ignored --nocapture`).

## Shared Cargo target

Every session builds in its own worktree, and with its own `target` a Rust workspace like this one takes tens of
gigabytes per session (up to 80 GB was seen on one machine). The node therefore starts every agent with
`CARGO_TARGET_DIR` set to one directory per repository: `<worktrees>/.cargo-target/<repo>`, as an absolute path.
Commands the agent runs inherit it, so `cargo build` and `cargo test` of all sessions of a repository share the
compiled dependencies, and only the crates a session changed are built again.

The cost: Cargo locks the target directory during a build, so two sessions that build at the same time wait for each
other ("Blocking waiting for file lock on build directory"). `cargo clean` in one session empties the directory for
all of them. Binaries are in `$CARGO_TARGET_DIR/debug`, not in the worktree's `target`.

- `shared_cargo_target = false` in `[agents]` switches it off for the whole node, and each worktree gets its own
  `target` again.
- A `CARGO_TARGET_DIR` in `[agents.kinds.NAME.env]` wins for that kind, for example a directory on a faster disk.
- The node's own environment does not count: a `CARGO_TARGET_DIR` in the shell that started the node is replaced.
- Deleting a session does not touch the shared directory. A worktree from before this change keeps its old
  `target`, which can be deleted by hand.

## Claude Code

| | |
|---|---|
| Adapter | `@agentclientprotocol/claude-agent-acp` 0.113.0, Apache-2.0 (session modes and background tasks checked in 0.115.1) |
| Agent | Claude Code, proprietary (Anthropic's commercial terms); the adapter depends on the Claude Agent SDK, also proprietary |
| Model | Anthropic's service; Claude Code has to be signed in on the node already, Taco never signs in |
| Checked | Claude Code 2.1.311 on a Linux node, requests answered on a Galaxy Tab and in a Windows 11 VM (`agent_devices.feature`) |

```toml
[agents.kinds.claude]
program = "node"
args = ["/home/me/acp/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"]
```

Install: `npm install --prefix /home/me/acp @agentclientprotocol/claude-agent-acp`. The adapter starts in an
auto mode in which it edits without asking; the dialect puts a new session into the mode `default` when the agent
offers it, so the edit reaches the inbox.

### Session mode

The chat header of a running session has a mode button with three choices: Default, Accept edits and Plan. They are
the ACP session modes `default`, `acceptEdits` and `plan`, switched with `session/set_mode` (request `SetMode` of the
agents service, protocol 5). Taco does not offer `auto` or `bypassPermissions`, because in them the agent acts without
asking. A session starts in Default. The button appears only for an agent that offers at least one of the three
modes, and the menu lists only the ones it offers, so Kilo and `taco-agent` show none.

- Default: every edit and command goes to the approvals inbox, except a read-only command when
  `auto_allow_read_only` is on (see "Read-only commands without asking").
- Accept edits: Claude Code edits files without asking. If the agent sends a request for an edit anyway, the node
  allows it once when every path lies inside the worktree and no project rule denies it; the chat line says
  "edit allowed by the session mode Accept edits". Commands, reads and edits outside the worktree still go to the
  inbox, and the review before the merge still applies.
- Plan: the agent plans and does not edit. When Claude Code leaves plan mode itself (after `ExitPlanMode`), the
  button follows the `current_mode_update` it sends.

The node keeps the mode in `sessions.json`, and a resumed session starts in it. A stopped session shows no button.
A device older than protocol 5 cannot read the session list of a newer node and says that the node runs a newer Taco.

### Background tasks

Checked in the adapter 0.115.1 (`dist/v1/acp-agent.js`, `dist/async-tasks.js`). When a command started with
`run_in_background` or a `Monitor` ends, Claude Code gets a task notification and starts a turn of its own, with no
prompt. The adapter reports the task's start and end (`task_started`, `task_notification`) only to JetBrains AIR,
in `_meta.jetbrains.air` after the client declares the capability `asyncTasks`; any other client, Taco included,
gets nothing about the task itself. What every client does get is that turn's output: `session/update`
notifications (text, tool calls) and permission requests while no `session/prompt` is open. No notification says
that such a turn started or ended.

Taco therefore shows the turn from its output. The first update outside a prompted turn marks the session as
working and adds the line "the agent started a turn on its own" to the chat. The turn counts as ended after three
seconds without output, once no tool call runs and no request waits (after two minutes a tool call whose end never
came no longer holds it). Then the chat gets "turn ended: EndTurn" and the session is idle again. Taco does not send a
prompt to wake the agent, because Claude Code wakes itself. Cancel turn sends `session/cancel` for such a turn too. A
message written during it goes to the agent at once, and the adapter adds it to the running turn.

The limits that follow from this: the end of the turn is a guess, so a model that pauses longer than three seconds
between two messages shows two turns. A background task does not outlive its session: stopping the session or the
node ends the adapter and the tasks with it.

A Rust agent that starts the `claude` already installed on the machine, without Node.js, is an experiment and is
not packaged or installed by anything: `docs/claude-adapter-spike.md`. As an agent kind it is `program = ".../taco-agent-claude"`.

The setup for working on this repository from Taco with a Claude Code session, including the editor tools under an organization's managed settings, is in `docs/develop-in-taco.md`.

## Editor tools and the session's worktree

The `taco-present` server of a session knows the session from the token in its URL (`/mcp/<token>`, one token per
session), so every path an agent passes to a tool is resolved against that session's worktree first. The display and
read tools (`taco_open_file`, `taco_highlight`, a range in `taco_mark`, `taco_show_diff`, `taco_read_buffer`) take:

- a path relative to the worktree, or an absolute path inside it: the session's version of the file;
- an absolute path inside the folder open in the editor of the following device (`ui.workspace_root` of
  `taco_ui_state`): the workspace's file, as before;
- anything else is refused with both roots in the message, and so is a path into `.git`.

`taco_open_file` on a worktree path makes the node read the file (1 MB at most, UTF-8 text only) and send its text
to the device. The editor shows it in a read-only tab named `main.rs (session <agent>)`, so the person can read the
agent's version before accepting the review without taking it for the workspace's file. The tab cannot be typed in
or saved; opening the file again replaces its text with the worktree's current one. A highlight or a range mark on a
worktree path is drawn in that tab, so the agent opens the file first. `taco_read_buffer` on a worktree path reads
the file on the node and answers without asking the device. A worktree file whose symbolic link leads out of the
worktree is refused.

The editing tools (`taco_edit_file`, `taco_save_file`, `taco_create_file`, `taco_rename_path`, `taco_delete_path`)
still change the editor's workspace: their paths are relative to it or absolute inside it. A path in the worktree is
refused with the reason, because the agent changes its worktree with its own file tools and the change reaches the
workspace through the review.

The presentation protocol is version 2 since this change. A device and a node of different versions exchange no
presentation commands, because an older editor would open a worktree path in its own workspace.

## Publishing a session's branch

Review offers "Push branch" (`git push -u <remote> agent/<name>`) and, on a node with `gh` in `PATH`, "Open pull request" (`gh pr create`). Both run on the node that hosts the session, under the node's own git credentials and `gh` login, and both wait for a confirmation in a dialog that names the remote, its URL and the branches. Details: `docs/develop-in-taco.md`, section "Working with the session". A node finds `gh` in `PATH`; `HostConfig::gh` sets another program, which the tests use for a stand-in.

## Editor tools when the organization blocks client MCP servers

Every session gets a loopback presentation MCP server named `taco-present` (see `docs/agent-present.md`), passed both in the ACP `session/new` `mcpServers` list and in the `TACO_PRESENT_MCP_URL` environment variable.

When Claude Code runs under an organization's managed setting `disableSideloadFlags`, the ACP adapter cannot attach client MCP servers and starts the session without its client-passed `taco-present`. Chat, file edits, commands, approvals and reviews continue to work; only the editor presentation tools (opening files, highlights, marks, diffs and web page proposals) are unavailable until `taco-present` is allowed and registered in user scope.

To restore `taco-present`:

1. **Allow the loopback MCP URL pattern in the organization's managed MCP policy:**

   ```json
   { "serverUrl": "http://127.0.0.1:*/mcp/*" }
   ```

2. **Register `taco-present` once in your Claude Code user scope** using `TACO_PRESENT_MCP_URL` with environment-variable expansion:

   ```sh
   claude mcp add --transport http --scope user taco-present '${TACO_PRESENT_MCP_URL:-http://127.0.0.1:9/mcp/none}'
   ```

   Keep the single quotes so the shell stores `${TACO_PRESENT_MCP_URL:-http://127.0.0.1:9/mcp/none}` literally for Claude Code to expand at session start. Keep the `/mcp/` path in the default fallback URL (`http://127.0.0.1:9/mcp/none`) so it matches the policy pattern `http://127.0.0.1:*/mcp/*`; outside Taco, where `TACO_PRESENT_MCP_URL` is unset, it points at the closed loopback discard port (`127.0.0.1:9`).

Even with the user-scope server active, the ACP adapter still reports that its own client-passed `taco-present` copy was refused by `disableSideloadFlags`. Once the session connects to `taco-present` (via the user-scope server), Taco automatically hides that notice.

## Kilo CLI (manual, optional)

Kilo CLI is not installed by the Taco Installer and is not in the feed. The user installs it with npm (the command below), and `scripts/agents-devices.sh` does the same for the device check. The entry is a manual one.

| | |
|---|---|
| Agent | Kilo CLI (`@kilocode/cli`) 7.4.22, MIT (a fork of OpenCode, which is MIT as well) |
| Model | any OpenAI-compatible endpoint through the provider package `@ai-sdk/openai-compatible` (Apache-2.0), which Kilo loads at the first start |
| Checked | a vLLM endpoint on a machine of the home network, model id `qwen` (Qwen3.8-Flash-Next, 409600 tokens of context), no API key, no Kilo account |

```toml
[agents.kinds.kilo]
program = "/home/me/kilo/npm/bin/kilo"
args = ["acp"]
[agents.kinds.kilo.env]
HOME = "/home/me/kilo/home"
XDG_CONFIG_HOME = "/home/me/kilo/xdg/config"
XDG_DATA_HOME = "/home/me/kilo/xdg/data"
XDG_CACHE_HOME = "/home/me/kilo/xdg/cache"
XDG_STATE_HOME = "/home/me/kilo/xdg/state"
KILO_CONFIG = "/home/me/kilo/kilo.json"
KILO_DISABLE_PROJECT_CONFIG = "1"
KILO_DISABLE_CLAUDE_CODE = "1"
KILO_DISABLE_EXTERNAL_SKILLS = "1"
KILO_TELEMETRY_LEVEL = "off"
KILO_DISABLE_SESSION_INGEST = "1"
KILO_DISABLE_MODELS_FETCH = "1"
KILO_DISABLE_AUTOUPDATE = "1"
KILO_DISABLE_SHARE = "1"
KILO_DISABLE_PRESENCE = "1"
KILO_DISABLE_CODEBASE_INDEXING = "1"
```

`/home/me/kilo/kilo.json` names one provider and nothing else:

```json
{
  "enabled_providers": ["local"],
  "model": "local/qwen",
  "small_model": "local/qwen",
  "autoupdate": false,
  "share": "disabled",
  "provider": {
    "local": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "Local model",
      "options": {"baseURL": "http://model.example:18301/v1", "apiKey": "none"},
      "models": {"qwen": {"name": "qwen", "tool_call": true}}
    }
  },
  "permission": {"edit": "ask", "bash": "ask"}
}
```

Install: `npm install -g --prefix /home/me/kilo/npm @kilocode/cli@7.4.22`.

Notes on Kilo:

- Kilo has no ACP mode that asks; it asks according to `permission` in its configuration. The two `"ask"` values
  are what makes its edits and commands reach the inbox. A Kilo configuration that says `"allow"` makes the agent
  edit its worktree without a request; the review before the merge still applies.
- The `HOME` and `XDG_*` variables keep the user's own Kilo configuration (with its other providers and keys)
  out of the agent that Taco starts. The `KILO_*` variables switch off the telemetry, the upload of sessions,
  the model list fetch from the Internet and the update check, so that the only network traffic is to the
  endpoint in `baseURL`.
- After an approved edit Kilo sends the client a request `fs/write_text_file`. Taco does not offer file system
  methods and answers with "method not found"; Kilo writes the file itself.
- A small model may follow the task with a command (for example `cargo test`) after the edit. That is a second
  request in the inbox. The script's task for Kilo says not to run commands so that the flow has one request.

## Taco agent

| | |
|---|---|
| Agent | `taco-agent` (`crates/taco-agent` in this repository), MIT, Rust, no Node.js and no third-party agent code |
| Model | an OpenAI-compatible server with tool calling (`provider = openai`, the default), or the Anthropic Messages API (`--provider anthropic`) |
| Checked | the scripted model server in CI (`agent_taco.feature`); the real model on the home network, on a Linux node with the requests answered in a Windows 11 VM (`agent_devices_taco.feature`) and on a Galaxy Tab with the APK of the preview feed (started in the app, request answered, diff accepted); installed from the preview feed on Linux and Windows: `docs/agents-check/taco/` |

`taco-agent` is a separate program that speaks ACP version 1 on stdio. The node starts it in the agent's worktree
like any other kind. Design and decisions: `ROADMAP.md`, D7 and phase 12.

Installed by the installer: the package `taco-agent` (`taco-agent[.exe]`, `LICENSE`, `THIRD-PARTY-NOTICES.txt`, built from
`crates/taco-agent` in the release workflow, see `docs/release.md`) is in the workload `agents`. `taco-installer install --package taco-agent
--taco-endpoint <url> --taco-model <id> [--taco-provider anthropic] [--taco-context-tokens <n>]` (or the fields of the window)
writes `[agents.kinds.taco]` with `program` set to that binary and the options as `args`, into the two `machine.toml` files
of the installer. A key goes in with `--taco-key-env` or `--taco-key-file` and is stored only in the `env` table of the entry
(`TACO_AGENT_KEY`, or `ANTHROPIC_API_KEY` for `anthropic`). The installer does not write `[agents.repos]`; the node hosts the agent
once the file lists a repository.

```toml
[agents.kinds.taco]
program = "/home/me/taco/taco-agent"
args = ["--endpoint", "http://model.example:18301/v1", "--model", "qwen"]
```

For an endpoint that wants a key, the key goes into the environment of the kind, not into `args`:

```toml
[agents.kinds.taco.env]
TACO_AGENT_KEY = "..."
```

The options, also in `taco-agent --help`. An option can also come from the environment of the kind where the
table says so.

| Option | Meaning | Default |
|---|---|---|
| `--provider` (`TACO_AGENT_PROVIDER`) | `openai` or `anthropic` | `openai` |
| `--endpoint` (`TACO_AGENT_ENDPOINT`) | base URL; `/chat/completions` or `/messages` is appended | none for `openai`; `https://api.anthropic.com/v1` for `anthropic` |
| `--model` (`TACO_AGENT_MODEL`) | model id | none for `openai`; `claude-sonnet-5-5` for `anthropic` |
| `--key-env NAME` | the environment variable that holds the key | `TACO_AGENT_KEY`; `ANTHROPIC_API_KEY` for `anthropic`, where it is required |
| `--context-tokens` (`TACO_AGENT_CONTEXT_TOKENS`) | size of the model's window | 32768 |
| `--max-output-tokens` | longest answer of one request (`anthropic` only) | 8192 |
| `--max-steps` | model requests in one turn | 40 |
| `--command-timeout` | seconds a command may run | 120 |
| `--no-thinking` | `chat_template_kwargs.enable_thinking = false` for a model that thinks first (`openai` only) | off |
| `--no-prompt-cache` | send no `cache_control` markers (`anthropic` only); for a server that refuses them | off: the system prompt and the tools are marked for caching |
| `--session-dir PATH` (`TACO_AGENT_SESSION_DIR`) | folder for saved session histories | `sessions` in `$XDG_STATE_HOME/taco-agent` or `~/.local/state/taco-agent` on Unix, `%LOCALAPPDATA%\taco-agent` on Windows |
| `--no-save-sessions` | turn session saving off | off |

Notes on the Taco agent:

- The key is read from the environment, sent only to the endpoint in an `Authorization: Bearer` header (`openai`)
  or `x-api-key` (`anthropic`), and does not appear in a log, in a message to the client, or in the environment of
  a command the agent runs. The HTTP client ignores proxy settings, so nothing but the endpoint is contacted.
- The model needs tool calling. For vLLM that means `--enable-auto-tool-choice` and a `--tool-call-parser`. Against
  a server that refuses tools the session continues as a chat without them and says so. See phase 12 of the roadmap
  for the whole behaviour, and `taco-agent` tests for the proof.
- What is asked and what is not: an edit, a new file and a command always go to the client as permission requests
  (kind `edit` with the diff, kind `execute`), where the project's `[agents]` policy and then a person decide. Reading,
  listing and searching inside the worktree ask nothing; a read outside the worktree or of a file that is secret
  by name (`.env*`, `*.pem`, `*.key`, `id_rsa*`) is asked as kind `read`.
- The agent runs a command itself, in the worktree, after it was allowed. It does not use the terminal methods of ACP
  because Taco offers none yet. The command does not inherit the key. A timeout of 120 seconds ends it with its
  process tree, and so does a cancel.
- `AGENTS.md` in the worktree (8,000 bytes at most) is added to the system prompt.
- Each session gets a random `taco-<32 hex>` id. Its `<id>.json` file in the session folder is created at `session/new`
  and updated after every tool step and every turn. On Unix the file is `0600`, a new folder gets `0700` and an
  existing one is left alone; on Windows a folder given with `--session-dir` takes the access rights of its parent
  folder. `taco-agent` does not write its own key or its environment to the file, but prompts, file contents that were
  read and the output of commands are part of the conversation and are saved as they are. One session must not be used
  by two processes at the same time, because the last one to write wins. `session/load` replays the saved messages and
  tool calls as `session/update` notifications and continues the conversation when the file exists, is at most 16 MiB,
  and its folder matches `cwd`; otherwise it returns an error so the node starts a fresh session. Own session and
  `.tmp` files untouched for 30 days are deleted at start without following symlinks inside the folder.
  `--no-save-sessions` (or an unusable folder) announces `loadSession: false`.
- The Anthropic provider has been run against the scripted server only; no key has been used with the real service.
  To turn it on, add a kind with `args = ["--provider", "anthropic"]` and the key in `[agents.kinds.NAME.env]` as
  `ANTHROPIC_API_KEY`, and check the first session by hand. The current ids are `claude-opus-5-5`,
  `claude-sonnet-5-5` and `claude-haiku-5-5`; `--model` takes any of them. Data goes to Anthropic's service then, which is
  a decision for whoever installs the agent, as for Claude Code.

## Other agents

Any agent that speaks ACP over stdio is configured the same way: a `program`, its `args` and the `env` it needs
(Gemini CLI, Codex through codex-acp, goose and OpenCode have ACP modes). Only Claude Code, Kilo CLI and the Taco
agent have been run with Taco; the others are not checked, and one that does not ask before it edits needs the
setting that makes it ask, as Kilo does.
