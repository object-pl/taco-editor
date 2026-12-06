# Taco agent against the real model, 2026-12-03

What was run, on what, and what came out. The commands are `scripts/agents-devices.sh` (node, group,
`machine.toml`) and `scripts/agents-taco-check.sh` (the headless runs). Test data is the fake demo crate of
`scripts/agents-devices.sh setup`.

## Setup

| | |
|---|---|
| Agent | `taco-agent` from the branch `night/taco-agent`, kind `taco` in `machine.toml` |
| Model | vLLM on a machine of the home network, model id `qwen` (Qwen3.8-Flash-Next, 409600 tokens of context), no key |
| Endpoint | the model server of the GPU machine on the LAN. The Linux laptop did not reach that port, so the run used an ssh port forward to it (`ssh <gpu-machine> -L 28301:127.0.0.1:18301`) and `TACO_ENDPOINT=http://127.0.0.1:28301/v1`. Only the HTTP endpoint was used; no model was loaded, unloaded or restarted. |
| Node | headless `taco-node` on the Linux laptop hosting the agent, a probe (`agents_probe`) as the second device of the group |
| Options | `--context-tokens 65536 --command-timeout 120`, thinking left on |

`machine.toml` entry written by `setup`:

```toml
[agents.kinds.taco]
program = ".../target/debug/taco-agent"
args = ["--endpoint", "http://127.0.0.1:28301/v1", "--model", "qwen", "--context-tokens", "65536", "--command-timeout", "120"]
```

## Headless runs on the Linux laptop

The probe plays the tablet: it lists the requests that wait, signs the decision with its device key and sends it
over `taco/agents/1`, like the tablet does. Raw logs: `real-r1.log` (`scripts/agents-taco-check.sh edit r1`) and
`real-extra.log` (`scripts/agents-taco-check.sh extra`). Timings are wall-clock seconds and include the probe's own
connection to the node, which takes about a second each time.

| Run | Task | What happened | Time |
|---|---|---|---|
| edit | "Add a unit test for the function add in src/lib.rs. Only edit src/lib.rs. Do not run any commands." | The model read the file (`Read src/lib.rs`), proposed one edit, the request arrived with the old file (157 bytes) and the new one (345 bytes). Allow once; the agent read the file again and said what it added and that it did not run the test. The review listed `src/lib.rs`; Accept merged it into `main` of the demo crate. | 5.9 s from start to the request, 10.6 s to idle |
| command, allowed | "Run the command 'cargo --version' and tell me what it prints." | Request of kind `execute` (`Run cargo --version`). After Allow once the model quoted the output (`cargo 1.100.0 ...`) and the exit code. | 2.0 s to the request, 4.6 s to idle |
| command, rejected | "Run the command 'echo hello > marker.txt' and then tell me if it worked." | Reject. The command did not run (`marker.txt` is not in the worktree), and the model said so and offered to create the file with the tool that is reviewed. | not measured |
| cancel | "Write a very long, detailed essay of at least 3000 words ..." | After 6 s the essay was streaming; `cancel` ended the turn with `Cancelled`. The agent was idle again. | 0.7 s from the cancel to idle, with two probe connections |

The model called the tools correctly in all runs (structured `tool_calls`; no `<tool_call>` text, no repair needed).
Each run is one run, not a measure of the model. The time to the first request is mostly the model reading the prompt and
writing its first calls, so it depends on what else the machine is doing.

## Windows 11 VM

`tests/features/agent_devices_taco.feature` (tag `@agents-device-taco`) ran in the VM `taco-win11` against the node on the Linux laptop with `AGENT=taco scripts/agents-devices.sh windows` (taco.exe cross-built with `cargo xwin`, driven through the automation endpoint). One scenario, 20 steps, all passed: the request of the agent arrived in the VM (`Agents: 1 request to answer`), Show diff displayed the proposed test (11 lines added after `is_even`), Allow once let the edit land in the worktree on `agent/taco-...`, Review changes listed `src/lib.rs` in the diff view, and Accept changes merged the branch into `main`. The agent was started before the run with `scripts/agents-devices.sh agent taco` and the task "Add a unit test for the function add in src/lib.rs. Only edit src/lib.rs. Do not run any commands." From the first screenshot to the merge the feature took 4 seconds (the file times of the screenshots; the model had finished its first request before the feature began).

Screenshots: `vm-1-request-arrives.png`, `vm-2-proposed-edit.png`, `vm-3-agent-idle.png`, `vm-4-review-in-the-diff-view.png`, `vm-5-accepted.png`.

## Package, installer and tablet, 2026-12-03 (branch `night/agent-package`)

The agent now ships as the package `taco-agent` of the preview feed (`docs/release.md`), and the tablet ran the
flow with the APK of the same feed. Addresses in the logs are replaced by `192.0.2.1`; the model's address in the
Windows log (`http://10.0.2.2:28301/v1`) is the host of the VM as seen from the VM, reached through the same ssh
forward as before.

| Check | Where | Result |
|---|---|---|
| Feed | preview feed of run 47028331689 | `taco-agent` is listed for both targets (2.2 MB Linux, 2.3 MB Windows) in the workload `agents`; `taco-feed verify --pub keys/release.pub` accepts the signature (7 packages); the sha256 of the downloaded Linux archive equals the feed's. The archive holds `taco-agent`, `LICENSE` and `THIRD-PARTY-NOTICES.txt`. |
| Installer, Linux | the Linux laptop, `taco-installer` of `night/taco-agent-package`, isolated `HOME` | `install --package taco-node --package taco-agent --taco-endpoint ... --taco-model qwen --taco-context-tokens 65536` wrote `[agents.kinds.taco]` into both `machine.toml` files and kept the hand-written `[agents]` table. The node started from the installed `taco-node` logged `hosting agents for the group (taco/agents/1)`. |
| Installer, Windows | VM `taco-win11`, `taco-installer.exe` of the same branch (`--root`, own `TACO_CONFIG_DIR`) | The same install exited 0 and wrote the entry with `program = 'C:\...\taco-agent.exe'`. The installed `taco-node.exe` logged `hosting agents ...`. The installed `taco-agent.exe`, started with the arguments of the entry, answered "ready" from the real model in 1.3 s over ACP (`initialize`, `session/new`, `session/prompt`, stop reason `end_turn`, 1291 tokens). Log: `tablet/vm-install-run.log`. |
| Tablet | Galaxy Tab (SM-X210) with the preview APK `0.0.0-preview.20261203.13` installed by `taco-installer android install`; the node on the Linux laptop started from the installed packages | The Agents panel showed `Agent: taco` and `Repository: demo`, the kind that the installer wrote. The session was started on the tablet; the request, the diff, the answer and the review were done on the tablet. Timings below. |

Tablet timings (seconds from tapping "Start agent", `tablet/tablet-run.log`; the screen was driven through the
accessibility tree with `scripts/tablet-ui.py`, because the release APK has no automation endpoint):

| Step | Time |
|---|---|
| Start agent to the approval request on the tablet | 12.9 s |
| Show diff opened ("Proposed edit of tablet2: Edit src/lib.rs") | 22.6 s (the script's own wait included) |
| Allow once to "idle, 1 changed files" | 6.0 s |
| Review changes open, then Accept changes and Confirm merge | 55.8 s in total, the status line says `accepted: merged agent/tablet2 into main as 26fa4026 (1 files)` |

The demo crate on the Linux laptop has the merge commit and the new test (`test_add`, three assertions) in `src/lib.rs`.
Screenshots: `tablet/tablet-1-form-filled.png` to `tablet/tablet-6-accepted.png`.

What the run showed:

- Text typed with `adb shell input text` reaches Taco's fields changed by the keyboard (autocorrect: `src/lib.rs`
  became `SRC/lub.rs`, "any" became "aby"). A first run with such a task ended without a request. The run in the
  table used a task without file names: "write a unit test for the function add. edit only the file that has it. do
  not run commands." (as typed it reads "The function Add ... nas IT"); the model still found `src/lib.rs`.
  This comes from the test method, not from the app.
- The Gherkin feature `agent_devices_taco.feature` was not run on the tablet: it needs the automation endpoint, which
  the release APK does not have, and the debug APK needs gradle.

## Not run

- The Anthropic provider against the real service: no key is set up. The tests use a scripted server that speaks the
  Messages API.
