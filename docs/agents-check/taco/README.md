# Taco agent against the real model, 2026-12-03

What was run, on what, and what came out. The commands are `scripts/agents-devices.sh` (node, group,
`machine.toml`) and `scripts/agents-taco-check.sh` (the headless runs). Test data is the fake demo crate of
`scripts/agents-devices.sh setup`.

## Setup

| | |
|---|---|
| Agent | `taco-agent` from the branch `night/taco-agent`, kind `taco` in `machine.toml` |
| Model | vLLM on a machine of the home network, model id `qwen` (Qwen3.8-Flash-Next, 409600 tokens of context), no key |
| Endpoint | `http://192.168.68.128:18301/v1`. LAPTOP-MZ1 did not reach that port, so the run used an ssh port forward to it (`ssh dgx-mz1 -L 28301:127.0.0.1:18301`) and `TACO_ENDPOINT=http://127.0.0.1:28301/v1`. Only the HTTP endpoint was used; no model was loaded, unloaded or restarted. |
| Node | headless `taco-node` on LAPTOP-MZ1 hosting the agent, a probe (`agents_probe`) as the second device of the group |
| Options | `--context-tokens 65536 --command-timeout 120`, thinking left on |

`machine.toml` entry written by `setup`:

```toml
[agents.kinds.taco]
program = ".../target/debug/taco-agent"
args = ["--endpoint", "http://127.0.0.1:28301/v1", "--model", "qwen", "--context-tokens", "65536", "--command-timeout", "120"]
```

## Headless runs on LAPTOP-MZ1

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

`tests/features/agent_devices_taco.feature` (tag `@agents-device-taco`) ran in the VM `taco-win11` against the node on LAPTOP-MZ1 with `AGENT=taco scripts/agents-devices.sh windows` (taco.exe cross-built with `cargo xwin`, driven through the automation endpoint). One scenario, 20 steps, all passed: the request of the agent arrived in the VM (`Agents: 1 request to answer`), Show diff displayed the proposed test (11 lines added after `is_even`), Allow once let the edit land in the worktree on `agent/taco-...`, Review changes listed `src/lib.rs` in the diff view, and Accept changes merged the branch into `main`. The agent was started before the run with `scripts/agents-devices.sh agent taco` and the task "Add a unit test for the function add in src/lib.rs. Only edit src/lib.rs. Do not run any commands." From the first screenshot to the merge the feature took 4 seconds (the file times of the screenshots; the model had finished its first request before the feature began).

Screenshots: `vm-1-request-arrives.png`, `vm-2-proposed-edit.png`, `vm-3-agent-idle.png`, `vm-4-review-in-the-diff-view.png`, `vm-5-accepted.png`.

## Not run

- The tablet (Galaxy Tab A9+): the APK has to be built with `cargo ndk` and gradle, and gradle was not found on the PATH of
  LAPTOP-MZ1.
- The Anthropic provider against the real service: no key is set up. The tests use a scripted server that speaks the
  Messages API.
