# Spike: Claude Code through an ACP adapter written in Rust

Question: can Taco talk to Claude Code through an ACP adapter written in Rust, without Node.js and without
redistributing any Anthropic code?

Answer: for the core loop, yes. `taco-agent-claude` (crate `crates/taco-agent-claude`, 1 750 lines of Rust without
tests, no new dependency) streams a reply, reads files, turns an edit and a shell command into ACP permission
requests, cancels a turn and resumes a session. It ran through Taco's real agents path (`AgentHost`, approvals inbox,
signed decision, worktree, review, accept) on the Linux laptop. The adapter it would replace, `claude-agent-acp` 0.114.0,
is 61 900 lines of TypeScript and most of that is features the CLI offers no documented way to reach; section 5 lists
them.

| | |
|---|---|
| Claude Code tested | 2.1.311 (native install on the Linux laptop, signed in by its owner; the spike never signed in or out and changed no setting of it) |
| Adapter read for translation | `@agentclientprotocol/claude-agent-acp` 0.114.0, commit `75376d1`, Apache-2.0 |
| Rust crate | `taco-agent-claude`, not part of any release build, not installed by anything |
| Recommendation | both (section 7) |

## 1. Licence handling

- Read and translated: the Apache-2.0 adapter. The attribution is in `crates/taco-agent-claude/NOTICE` and in the header of
  `src/translate.rs`. The translated parts are the table of Claude Code tool names to ACP kinds and titles, the diff
  content of `Edit` and `Write`, and the shape of the permission options.
- Not read, not copied, not ported: `@anthropic-ai/claude-agent-sdk` and the `claude` binary. The adapter's imports of
  SDK types were left alone; its use of SDK calls (`canUseTool`, `interrupt`, `setModel` ...) was read as the adapter's
  own code, which is how the table in section 5 knows what the SDK is used for.
- The CLI side comes from Anthropic's public documentation (`https://code.claude.com/docs/en/cli-reference`,
  `https://code.claude.com/docs/en/headless`, `https://code.claude.com/docs/en/hooks`) and from the JSON the CLI printed
  in the test runs below. The Agent SDK reference pages were not used either.
- The crate starts the `claude` that the user installed (`TACO_CLAUDE_PATH`, default `claude` on the `PATH`). It
  contains and ships nothing of Anthropic's.
- Open point for the owner, not decided here: whether Anthropic's terms allow a third-party program to start the user's own
  signed-in `claude -p` for them. The adapter uses no token and no credential file, only the CLI, but the terms were
  not checked in this spike.

## 2. How the adapter drives the CLI

One `claude` process per ACP session, started at the first prompt in the session's working directory:

```text
claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages
       --settings '{"hooks":{"PermissionRequest":[{"matcher":"*","hooks":[{"type":"command",
                    "command":"<taco-agent-claude>","args":["hook","http://127.0.0.1:PORT/hook/TOKEN"],"timeout":3600}]}]}}'
       (--session-id UUID | --resume UUID)  [--model M]  [options given to taco-agent-claude]
```

- A prompt is one line on the CLI's stdin: `{"type":"user","message":{"role":"user","content":[...]}}`. The process stays
  open between prompts.
- Output lines are translated by `src/translate.rs` (one unit test per line shape): text and thinking deltas to
  `agent_message_chunk` and `agent_thought_chunk`, `tool_use` to `tool_call`, `tool_result` to `tool_call_update`,
  `TodoWrite` to `plan`, `result` to the stop reason, `usage` and cost.
- Approvals: the hook command is the adapter binary itself. It posts the hook input to a server the adapter runs on
  `127.0.0.1` (random port, a random token per session in the path) and prints the answer. The adapter turns the
  request into `session/request_permission` with the tool call (for `Edit` and `Write` with ACP `diff` content), waits for
  the client's answer and returns `allow` (with the input unchanged) or `deny`. Options offered: allow once, always
  allow (remembered by the adapter for the session: a command exactly, any other tool by name) and reject.
- The mode `acceptEdits` is implemented in the adapter: it answers edit requests itself. Taco puts a new session into the mode
  `default` when the agent offers it, so Taco's own policy and inbox decide.
- Cancellation: `session/cancel` sends SIGINT to the process and denies waiting approvals. Five seconds later the process
  is killed if it is still there.
- Resume: `session/load` and `session/resume` start the next process with `--resume UUID`. The conversation is not replayed
  to the client (see section 5).
- Alternative approval route behind `TACO_CLAUDE_APPROVAL=mcp`: an MCP server over HTTP given with `--mcp-config` and
  `--permission-prompt-tool mcp__taco__approve`. It exists in the code and has unit tests against a scripted client, but it
  was never run against the real CLI, because this account's managed settings reject `--mcp-config` (section 4).
- Environment: `TACO_CLAUDE_PATH`, `TACO_CLAUDE_MODEL`, `TACO_CLAUDE_APPROVAL`, `TACO_CLAUDE_DEBUG`. Every command line argument is
  passed on to each `claude` process, so `--model`, `--allowedTools`, `--disallowedTools` and `--settings` come from the
  `args` of `[agents.kinds.NAME]` in `machine.toml`.

```toml
[agents.kinds.claude-rs]
program = "/home/me/bin/taco-agent-claude"
args = ["--allowedTools", "Read", "--disallowedTools", "WebFetch"]
[agents.kinds.claude-rs.env]
TACO_CLAUDE_MODEL = "sonnet"
```

## 3. What was run

All runs on the Linux laptop (Linux), model alias `haiku` to keep the cost down, a fake crate with one function. About 25
short turns in all. The CLI reported 0.003 to 0.006 USD per turn, so the total is estimated at about 0.1 USD.

| Check | Result |
|---|---|
| `cargo test -p taco-agent-claude` | 19 unit tests pass (translation, MCP server, hook command, matching) |
| `direct_acp_flow` (a scripted ACP client against the binary) | passes: streamed reply "pong" with `usage_update` and cost; a read announced as `read`, no request; an `Edit` as a permission request with `diff` content, allowed once, file changed; `Bash` rejected (nothing ran) and allowed (ran) |
| `cancellation_of_a_running_command` | passes: `sh -c 'sleep 100; ...'` ended within a few seconds of the cancel, stop reason `cancelled`, the command did not finish, the next prompt in the same session answers |
| `cancellation_while_a_request_waits` | passes: the cancel is the answer to the waiting request, stop reason `cancelled`, nothing ran |
| `resume_in_a_second_process` | passes: a new adapter process, `session/load`, the model remembers a word from the first process |
| `through_the_taco_agent_host` | passes: the same binary as agent kind in `AgentHost`; the request arrives in the approvals inbox with the edit (`old`/`new` text), a signed decision of a device in the group lets it through, the file changes in the worktree on `agent/rs`, the snapshot shows tokens and cost, the review lists `src/lib.rs` as modified, accept merges into `main` |

Run again: `TACO_CLAUDE_MODEL=haiku cargo test -p taco-agent-claude --test real -- --ignored --nocapture --test-threads=1`.
The tests need a signed-in `claude` and are ignored by default, so CI does not run them.

Not run: Windows (the code compiles and the unit tests run there in CI; SIGINT cannot be sent to a child there and the code kills
the process instead, untested), images in prompts, `session/set_model`, client MCP servers (`mcpServers` of
`session/new`), the Taco apps' UI on top of it (Taco's `agents.rs` starts new sessions only; `session/load` is not
used by Taco yet).

## 4. What broke or is fragile

1. **`--mcp-config` is refused on a machine with managed settings.** The owner's account has `disableSideloadFlags`: the CLI prints
   "`--mcp-config` is disabled by your organization's managed settings" and exits before the first message. A project
   `.mcp.json` was not connected either, so `--permission-prompt-tool mcp__taco__approve` was "not found". This is the route the
   task named, and it does not work on a machine like the owner's. The npm adapter does not depend on the flag: it gives
   the SDK MCP servers over the SDK's stdin channel. The Rust adapter has no documented equivalent. Approvals therefore go
   through a `PermissionRequest` hook given with `--settings`, which this policy allows. It follows that client MCP servers
   (`--mcp-config`) are unavailable on such machines too.
2. **The hook input has no tool call id** (documented: "without `tool_use_id`"). The adapter matches it to the announced call by
   tool name and tool input, oldest first. Two identical calls in flight are told apart only by order. A hook that
   matches nothing still gets a request, with an id of its own.
3. **SIGINT ends the turn and the process.** Observed on 2.1.311: after SIGINT the CLI prints a `result` with
   `subtype: error_during_execution`, `terminal_reason: aborted_tools`, then exits with status 0. The SDK's `interrupt()` keeps
   the process, SIGINT does not. Every cancel costs a new process with `--resume` on the next prompt (start-up plus
   re-reading the context from the cache). A first version wrote the next prompt to the dying process and lost it; the adapter now
   drops the process when a cancelled turn ends.
4. **Several details are observed, not documented**: the `result` line's `terminal_reason`, the per-turn `usage` and `modelUsage`
   (usage sums all API calls of a turn, so the "context used" figure of the adapter's `usage_update` is too high for a
   turn with many tool calls), `system` subtypes (`task_started`, `task_notification`, `thinking_tokens`, `permission_denied`), the
   `tool_use_result` and `tool_result_meta` fields. The unit tests keep the shapes seen on 2.1.311; a CLI update can change
   them without notice (the CLI changes every few days).
5. **The user's own configuration applies to the agent**: `~/.claude` settings, memory, `SessionStart` hooks and the
   user's MCP servers load in every process. `--bare` would leave them out but "never reads OAuth credentials", so it works
   with an API key only, not with the signed-in account.
6. **Tool permissions follow the CLI**: reads in the working directory and a set of read-only commands (`sleep` among them) run
   without any request, so Taco's inbox sees only what the CLI itself would ask about.
7. **Edits arrive as the snippet** the model gave (`old_string`, `new_string`), as with the npm adapter. The review of the
   result is the git diff of the worktree, which does not depend on it.
8. Hook and MCP URLs contain a session token and are visible in the process list of the same user.
9. The hook subprocess adds start-up time to every approval (a second process of the adapter binary).

## 5. Capabilities of `claude-agent-acp` 0.114.0

Source: `src/v1/acp-agent.ts` (12 000 lines), the 60 files of `src/`, `README.md` and `docs/`. Status:

- **doc**: a documented CLI option, hook, subcommand or message gives it.
- **obs**: only through behaviour seen in test runs (undocumented message fields, transcript files); works today, may change.
- **sdk**: no documented way with the CLI alone; the adapter uses an SDK control request or an in-process SDK feature.
- "spike" says what the Rust spike implements.

| Capability | Status | Note |
|---|---|---|
| `initialize`, capabilities, `agentInfo` | doc | adapter's own; spike answers `loadSession`, images, embedded context, MCP http/sse |
| New session with working directory | doc | `--session-id UUID`; spike |
| Prompt with text | doc | stream-json input line (the line's shape was observed; the headless page names the format only); spike |
| Prompt with images, embedded resources, `@` mentions | obs | image blocks in the user message; spike builds them, images not run |
| Streaming text and thinking | doc | `--include-partial-messages`; line shapes observed; spike |
| Tool call reports, titles, kinds, locations | doc | stream-json `tool_use` and `tool_result`; mapping translated from the adapter; spike |
| Diff content of `Edit`, `Write`, `MultiEdit` in the call | doc | built from the tool input; spike |
| Exact final patch after an edit (`PostToolUse` `structuredPatch`, AIR diff patch) | doc | `PostToolUse` command or http hook; not in spike |
| Permission requests for tools | doc | `--permission-prompt-tool` (needs `--mcp-config`, refused under `disableSideloadFlags`) or a `PermissionRequest` hook; spike uses the hook, MCP route unverified |
| Permission option sets with rules ("allow `Bash(cargo test:*)`", "allow for the session") | doc | hook input has `permission_suggestions`, hook output has `updatedPermissions`; spike keeps its own session memory instead |
| Edited input in an approval | doc | `updatedInput` in the hook output; spike passes the input back unchanged |
| Permission modes at start (`default`, `acceptEdits`, `plan`, `auto`, `dontAsk`, `bypassPermissions`) | doc | `--permission-mode`; spike has `default` and `acceptEdits` in the adapter |
| Permission mode switched during a session | sdk | `setPermissionMode` control request; workaround: restart with `--resume --permission-mode`, which loses the running turn |
| Model at start | doc | `--model`; spike |
| Model switched during a session | doc | restart with `--resume --model` (spike, idle sessions); `/model NAME` is accepted as a prompt in `-p` per the headless page, not run |
| List of models, effort levels, fast mode as config options | sdk | `supportedModels()`; `--effort` and `/effort NAME` exist (doc) for the choice itself |
| Cancel a turn | doc | SIGINT (documented); the process ends too (obs); spike. `interrupt()` that keeps the process is sdk |
| Cancel a queued message | sdk | `cancelAsyncMessage` |
| Steering: a message into a running turn | obs | a second stream-json user message is queued by the CLI; `interrupt_send_now_v1` and `msg_lifecycle_v1` appear in `system/init` `capabilities`; not in spike |
| Prompt queueing | doc | messages written to stdin while a turn runs are queued |
| Resume a stored session | doc | `--resume UUID`; spike |
| Replay of the history on `session/load` | obs | needs the transcript file (`transcript_path` is in every hook input; the JSONL format is not documented); not in spike |
| List sessions, titles, archive, rename, session index across projects | obs | transcript directories under `~/.claude/projects`; `--name` and `/rename` are doc; `claude agents --json` lists only background sessions |
| Fork a session | doc | `--resume UUID --fork-session` |
| Fork or rewind at a chosen message (`cursorId`, `resumeSessionAt`) | sdk | the adapter copies and cuts transcripts itself (obs) |
| Rewind of file changes (`rewindFiles`, file checkpointing) | sdk | no CLI option in print mode |
| Slash commands: run | doc | `/name` in the prompt for skills and custom commands; `/model`, `/effort`, `/fast`, `/rename`, `/config key=value`, `/output-style` take arguments in `-p` |
| Slash commands: the list for the client (`available_commands_update`) | obs | `slash_commands` in `system/init` |
| `/mcp` status, reconnect, enable, disable | sdk | `mcpServerStatus`, `reconnectMcpServer`, `toggleMcpServer`; plain `/mcp` prints a text summary (doc) |
| `/plugin`, `/marketplace` | doc | `claude plugin ...` subcommands, which the adapter runs; reload of a live session's plugins is sdk (`reloadPlugins`) |
| MCP servers of the client (stdio, http, sse) | doc | `--mcp-config`; refused under `disableSideloadFlags` |
| MCP servers served by the client over ACP (`"type": "acp"`) | sdk | in-process SDK MCP servers, no CLI equivalent |
| MCP OAuth for a server that needs sign-in | sdk | `mcpAuthenticate` |
| Elicitation: `AskUserQuestion`, MCP form and URL elicitation | doc | `PermissionRequest` hook with `updatedInput`, `Elicitation` hook; none run in the spike |
| Plans and task lists | doc | `TodoWrite` input to `plan` (spike); `TaskCreated` and `TaskCompleted` hooks for the Task tools; plan file by hook |
| Subagent transcripts nested in the parent tool call | doc | `parent_tool_use_id`, `--forward-subagent-text`; spike shows nested tool calls and drops nested text |
| Native subagent sessions, background subagents, async tasks | obs | `task_started`, `task_notification` messages (seen), `SubagentStart` and `SubagentStop` hooks (doc); stopping a task and reading its output are sdk (`stopTask`, `getTaskOutput`) |
| Background commands and their output | obs | tool results and task messages; reading later is sdk |
| Terminal output channel for `Bash` | obs | final `tool_result` only; live output has no documented message |
| Usage, cost and context window | doc | `result` line with `usage`, `total_cost_usd`, `modelUsage`; spike; live `getContextUsage` is sdk |
| Context compaction notices, idle compaction, `/compact`, clear context | obs | `PostCompact` hook is doc; messages and the `/compact` flow in stream-json were not run |
| Auth status and methods, login and logout | doc | `claude auth ...` subcommands; Taco never signs in; `apiKeySource` in `system/init` (obs) |
| Gateway and provider routing (`providers/*`) | doc | `ANTHROPIC_BASE_URL`, Bedrock, Vertex and Foundry environment variables |
| Retry notices and structured failures | doc | `system/api_retry` events; not in spike (a failed result becomes an ACP error) |
| System prompt additions from the client | doc | `--append-system-prompt`, `--system-prompt` |
| Settings and managed policy handling | doc | `--settings`, `--setting-sources`; the adapter reads `disableSideloadFlags` to explain a missing MCP server, which the CLI also reports |
| Prompt suggestions | doc | `--prompt-suggestions` |
| Remote control sessions (`sdk-url`) | doc | `--remote-control`; not looked at |
| Session read and follow of a transcript another process writes | obs | transcript files |
| Hooks as callbacks (`PostToolUse`, `PostModelSwitch`, `SubagentStart` ...) | doc | command and http hooks to the adapter's own server; no callbacks |
| Standalone executable that bundles the CLI | n/a | not wanted here: the CLI is the user's own |

Counting the 51 rows by status: 32 doc, 10 obs, 8 sdk, 1 not applicable. A row whose parts fall in two statuses carries the one
that decides whether the whole row works. The spike implements about 15 rows fully or in part, which are the ones that Taco's
approvals-and-review flow uses.

## 6. Cost of the two routes

| | npm adapter (today, D4) | `taco-agent-claude` |
|---|---|---|
| Runs on | Node.js, the adapter and the proprietary SDK installed from npm on the user's machine | the user's `claude` and one Rust binary |
| Size to maintain | none for Taco (upstream) | 1 750 lines now; every feature in section 5 marked obs or sdk would be a parser of undocumented output or not possible |
| Follows CLI changes | upstream releases within days | Taco's release cycle; output fields of the CLI are not versioned |
| Works where managed settings reject sideloaded flags | yes (SDK channel) | approvals yes (hook), client MCP servers no |
| Cancel | process stays | process restarts, `--resume` |
| Anthropic code in the picture | the SDK is installed by the user, never redistributed by Taco | none |

## 7. Recommendation

Both, with different jobs.

- Keep the npm adapter as the default way to run Claude Code in Taco, fetched on the user's machine as today. It has the
  features of section 5 that the CLI does not offer (live mode and model switching, rewind, MCP over ACP, task control, history
  replay), it is maintained upstream, and it works on a machine whose organization restricts sideloaded flags.
- Build `taco-agent-claude` into an optional agent kind for machines without Node.js (a tablet, the Windows VM, a plain
  server), limited to what Taco's flow needs: prompts, streaming, tool calls, approvals, cancel, resume with replay from the
  transcript. It should not aim at parity with the npm adapter. What would still be needed before it is more than a spike: replay
  on `session/load` (parses the transcript, an undocumented format), a test on Windows (cancel without SIGINT), a check of the
  CLI shapes on each new Claude Code version (a recorded-lines test per version), a decision on `permission_suggestions` for
  "always allow", the use of `session/load` by Taco's `agent.rs`, and an answer to the terms question in section 1.
- Do not build it "fully". The rows marked sdk cannot be reproduced, and the rows marked obs make the adapter depend on output
  that Anthropic does not promise to keep.

Merging: the crate is a workspace member and builds in CI, but no release job builds it (`release.yml` names its binaries),
no package contains it, and nothing in the installer refers to it. Its tests that need a signed-in `claude` are ignored.
