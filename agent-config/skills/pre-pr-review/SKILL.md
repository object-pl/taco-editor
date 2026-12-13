---
name: pre-pr-review
description: Reviews the current branch before a pull request with the same review agents the pull request review uses, and writes a report of what a reviewer would flag. Run by hand, before opening a pull request or at any time during the work. Does not fix, commit or post anything.
disable-model-invocation: true
argument-hint: "[target branch | base..head]"
---

# Pre-PR review

The developer runs `/pre-pr-review` in their session on the branch. The review agents, the verifier and the finding format are the ones of the pull request review ([chapter 7](https://github.com/object-pl/object-engineering/blob/main/guide/07-pull-request.md)), so what this review finds is what the reviewer's agents would find later. The skill writes a report and stops. Fixing is a separate request of the developer.

## Steps

1. **Range.** The argument is a target branch or a range `base..head`. Without an argument the target is `develop`, where task branches of this project are merged; a release pull request names `main`. For a target branch, `git fetch` it and take `base=$(git merge-base origin/<target> HEAD)`. The review covers the working tree against `base`, uncommitted changes included.
2. **Folder.** Create, inside the repository and nowhere else (not a session scratch folder), `.review/<branch name with / replaced by ->/<date-time>/`. When `.review/` is not ignored by git, add it to the file that `git rev-parse --git-path info/exclude` names (in a linked worktree `.git` is a file, so the path is not always `.git/info/exclude`). Write:
   - `diff.patch`: `git diff <base>`;
   - `files.txt`: `git diff --numstat <base>`;
   - `commits.txt`: `git log --format='%h %G? %an %s' <base>..HEAD`.
3. **Checks.** Run `bash tools/pre-pr-checks.sh <base> <folder>` as a command of its own, with nothing chained before or after it, so that the project's permission rule for it matches. Run it in the foreground with a timeout long enough for the test suite, and wait for it: the reviewers read its results, so none of them starts before it ends. It writes `checks.txt` and the logs. When the script does not exist, write "checks not configured" into `checks.txt` and go on. When the build failed, stop here and show the end of its log: a review of code that does not build is wasted.

   The rule matches only the bare command, so variables that cargo needs on a machine (the Homebrew paths from `AGENTS.md`, "Working in a Taco session") cannot be written before it. They come from the environment the session was started in or from `env` in `.claude/settings.local.json`; with a prefix the command waits for approval. A check that cannot run on this machine is skipped with `PRE_PR_SKIP` set the same way, and the report lists it as skipped.
4. **Context.** Read from the wiki and write into the folder, as far as the project has them: the project rules (`rules.md`), the test suite page (`test-suite.md`), the end state of the task (`end-state.md`), and the "Agent decisions" and "Exceptions to rules" sections of the roadmap (`decisions.md`, `exceptions.md`). The wiki workspace is named in `AGENTS.local.md`; the files in `.review/` are not committed, but nothing from the wiki goes into a tracked file. The task is the `TACO-<number>` in the branch name or the roadmap; when none can be found, the review runs without an end state.
5. **Reviewers.** Start in parallel, each as a subagent with the folder path and nothing else:
   - `reviewer-bugs`, `reviewer-security`, `reviewer-architecture` always;
   - `reviewer-performance` when the change touches source code outside tests;
   - `reviewer-end-state` when `end-state.md` exists.

   When the reviewer agents are not installed in `.claude/agents/` yet, for example before the owner has run `scripts/install-agent-config.sh`, start general-purpose subagents whose prompt is the text of the file in `agent-config/agents/` followed by the folder path. Their tools are then not restricted, so tell each to only read, and say in the report that the run used this fallback.

   When `diff.patch` has more than about 3,000 changed lines, split the changed files into parts along folders or commits, and start the reviewers once per part with a `part.txt` listing that part's files.
6. **Collect.** Read each reviewer's JSON. Drop findings without a scenario, and `code` findings without a file and a line. Keep at most five Nits per reviewer. Merge duplicates: the same place and the same failure is one finding. Every changed file of `files.txt` that a reviewer it applies to did not list in `covered` is a gap in the report, and so is `rules.md` missing from a reviewer's `context`.
7. **Verify.** Start one `verifier` per Important finding, in parallel, with the finding, the folder path and the target branch. Drop the refuted ones. Unclear ones stay, marked as unverified.
8. **Report.** Write `findings.json` (all findings with the verdicts) and `report.md`:
   - the checks, failed first;
   - Important findings with file and line, scenario and the verifier's evidence;
   - unverified findings and what is missing to settle them;
   - Pre-existing, then Nit;
   - gaps in coverage and the reviewers' notes.

   Print a summary in the session: the counts per tag, the failed checks and the Important findings one line each, and the path of `report.md`.

The skill changes no file outside `.review/` and the exclude file, apart from files that the project's own checks regenerate (the web bundle in `web/dist/`, which git ignores), does not commit, push or post, and does not start a second round on its own. After the report, the developer fixes what they accept, or asks the session to, and runs the review again when the change was large.

## Cost

The review starts three to five agents plus one verifier per Important finding, each reading the change in full. On a change of a few thousand lines that is several minutes and a noticeable part of a daily usage limit, so run it before a pull request and after large rework rather than after every commit. The checks alone take longer than the agents on this workspace: the full test suite and the wasm32 build of the web bundle.
