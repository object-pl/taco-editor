# Agents: the `[agents]` section of `machine.toml`

Taco is a generic ACP client (Agent Client Protocol, version 1 over stdio) and bundles no agent. A node
hosts an agent when `machine.toml` in its group directory lists at least one repository and one agent kind.
A device names a kind and a repository; it never names a program or a path. The licence of an agent, and of
the model behind it, is the licence of whoever installs it on a machine.

```toml
[agents]
worktrees = "/home/me/taco-agents"   # optional; default is a folder `agents` next to the group directory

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
`scripts/agents-devices.sh` writes both entries below into a test group and runs the check of criterion 4 on
the tablet and in the Windows VM (`scripts/agents-devices.sh setup`, `AGENT=kilo scripts/agents-devices.sh android`).

The Taco Installer (`object-pl/taco-installer`) installs Kilo CLI and the Node.js it runs on as the
packages `agent-kilo` and `node-runtime` (workload "Agents") and writes the `[agents.kinds.kilo]` entry of `machine.toml`
that points at them. Taco and its feed contain only permissive code, so Claude Code is not a package: its adapter is
proprietary in part and has to be installed from npm (see "Claude Code"). What the archives hold and how they are made:
`docs/release.md`, section "Upstream packages". In an archive Kilo is `node_modules/@kilocode/cli/bin/kilo`, started with the `node` of `node-runtime`. The installer's tests (Linux, Windows VM, tablet) found that the node reads these entries from the `machine.toml` in its group directory without any change on the Taco side.

## Claude Code

| | |
|---|---|
| Adapter | `@agentclientprotocol/claude-agent-acp` 0.113.0, Apache-2.0 |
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

A Rust agent that starts the `claude` already installed on the machine, without Node.js, is an experiment and is
not packaged or installed by anything: `docs/claude-adapter-spike.md`. As an agent kind it is `program = ".../taco-agent-claude"`.

## Kilo CLI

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
      "options": {"baseURL": "http://192.168.68.128:18301/v1", "apiKey": "none"},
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

## Other agents

Any agent that speaks ACP over stdio is configured the same way: a `program`, its `args` and the `env` it needs
(Gemini CLI, Codex through codex-acp, goose and OpenCode have ACP modes). Only Claude Code and Kilo CLI have been
run with Taco; the others are not checked, and one that does not ask before it edits needs the setting that
makes it ask, as Kilo does.
