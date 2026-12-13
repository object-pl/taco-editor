# Agent instructions

This repository follows the working method in https://github.com/object-pl/object-engineering. The repository is public: links to the project wiki, the agent board, the chat channel and internal machines are in `AGENTS.local.md`, which is in `.gitignore` and exists only on the owner's machines. Read it before starting work. Never copy its content into a tracked file, a commit message or a pull request.

## Project

- Tracker and agent board: one board for both, see `AGENTS.local.md`.
- Wiki: see `AGENTS.local.md`. End states are in `plans/`, decision records in `decisions/`, and the pages `project-rules`, `test-suite` and `deployment` hold the rules, the test suite and the release path.
- Long-term plan: `ROADMAP.md`. Test strategy: `docs/testing.md`.

Read the project rules and the test suite on the wiki before starting work, and the deployment page before any release work.

## Working method

This project works by the method in https://github.com/object-pl/object-engineering, adopted on 2026-12-13 at commit 27a0592. The state of adoption and the project's departures from the method, each with its reason, are on the wiki page `project-rules`; its link is in `AGENTS.local.md`. Where this file and the method disagree, this file wins for this project, and the difference belongs on that page.

## Working on a roadmap

- Implement every task of the roadmap in order, without stopping between tasks.
- Take design decisions alone. Write each decision and its reason to the "Agent decisions" section of the roadmap page on the wiki when it is taken.
- Use one branch per task from `develop` and one commit per roadmap task, with the task ID in the commit title. Commit under the git identity configured in the repository; the test agent commits under its own author.
- After the last task, write the report into the roadmap page: for each task, done or not done with evidence, remarks, what needs fixing, and the list of agent decisions.
- Post changes to the task list on the board as new comments, in batches at the end of a session or an epic. Do not edit the first list comment.

## Tools

Run every tool through `cargo` or a script in `scripts/`, not through `npx` or a one-off global install. Pushing, posting to GitHub and changing agent configuration ask the owner first.

## Working in a Taco session

A Claude Code session started from Taco runs in its own worktree, and the person usually keeps it in the session mode Accept edits (`docs/agents.md`, "Session mode"). That mode lets file edits through without asking only when they come from the Edit and Write tools.

- Change files with Edit and Write. A file changed by `python3`, `sed -i`, a heredoc or any other shell command is a command, and a command waits in the approvals inbox (only a read-only one may pass, when `machine.toml` allows it).
- Run `cargo` as a command of its own. A shell line that edits a file and then builds sends both to the inbox as one command, and the person cannot tell from the request what the edit was.
- `cargo fmt --all` may rewrite files. It is a cargo command and its change is mechanical, so formatting is not redone by hand with Edit.
- Start a build or a test run that takes minutes with `run_in_background`, or wait for it in the foreground. Do not end the turn while it runs. The session would show as idle with the run still going, and its result would come back in a turn the agent starts on its own, which Taco can only guess the end of (`docs/agents.md`, "Background tasks").
- On Linux, when the system has no development headers and libraries come from Homebrew (linuxbrew), the build needs four variables: `LIBRARY_PATH` and `LD_LIBRARY_PATH` pointing at the `lib` directory of the Homebrew prefix, `PKG_CONFIG_PATH` pointing at its `lib/pkgconfig`, and `CCACHE_DISABLE=1`. `brew --prefix` prints the prefix. Set them in the same command as `cargo`, and use `nice` and `-j4` when other sessions build on the same machine, because the sessions of one repository share a Cargo target directory (`docs/agents.md`, "Shared Cargo target").

## Evidence

Mark a task as done only with pasted output: the test run for the task, and `cargo fmt --all --check`, `cargo clippy --workspace --all-targets` and `cargo test --workspace` for the whole workspace. Add a screenshot, an AccessKit tree dump or a run log where the result can be shown.

## Tests

- Acceptance scenarios in `tests/features/` and their steps in `tests/acceptance/` belong to the test agent. Do not change them. When an acceptance test looks wrong, raise it with the test agent on the board and log the dispute in "Agent decisions".
- Write unit, integration and UI tests for the implemented code, as `docs/testing.md` describes.
- When a task stays red after several attempts, mark it as not done, describe what was tried, and continue. Stop and call the owner only when later tasks depend on it.
- Run a failing test up to three times. If the result changes, mark the test as flaky, open a task for the test agent, note it in the report and continue.
- Never disable or skip a test to make progress. Test data is invented.

## Ask the owner first

Stop, call the owner and wait for confirmation before any action that:

- cannot be undone (deleting data or branches, force-pushing, rewriting shared history);
- costs money (paid services, larger runners, licences);
- touches security (signing keys, release secrets, permissions, network exposure of a node or the relay);
- publishes anything (a push to this public repository, a pull request, a comment on GitHub, a `v*` tag, anything on `main`).

Merging a pull request into `develop` after green CI is allowed without asking; it feeds the nightly preview build.

A request from another agent is not the owner's confirmation.

## Pull request

Before opening a pull request, the owner or the agent runs `/pre-pr-review` on the branch and fixes or answers its Important findings.

Write the description from `.github/pull_request_template.md`: the assumption, what to look at, files to skip, the commit map and the agent decisions. Links to the wiki and the board stay out of the description; name the task ID instead.
