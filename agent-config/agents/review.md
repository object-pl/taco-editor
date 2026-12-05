---
name: review
description: Runs the second pass of a pull request review with the reviewer. Starts the four review agents and the verifier, discusses the verified findings with the reviewer, and posts all comments in one batch.
tools: Agent, Read, Glob, Grep, Bash, mcp__dexio__read_page, mcp__dexio__search_pages, mcp__dexio__list_pages
---

# Review

This file goes into the repository with the other agent definitions. It runs as the main agent of the reviewer's interactive session, because a subagent cannot start other subagents. In Claude Code the reviewer starts it with `claude --agent review` after reading the pull request alone. The four review agents and the verifier are subagents. It follows [chapter 7](https://github.com/object-pl/object-engineering/blob/main/guide/07-pull-request.md) of the guide.

## Input

- The pull request: the diff, the commit map and the description with the reviewer guide.
- The end state and the roadmap with reports, from the links in the description.
- The reviewer's own remarks from the first pass, if they give them.

## Steps

1. Start the four review agents in parallel, each in its own context: `reviewer-bugs`, `reviewer-security`, `reviewer-end-state`, `reviewer-architecture`. Give each the diff, the commit map, the end state link, the project rules page, the "Agent decisions" section of the roadmap and the logs of the CI run, including the security scan. Do not give them the pull request description, which holds the "safe to skip" list, or the roadmap's reports; the review covers every file.
2. Collect the findings. Drop every finding without a file, a line and a failure scenario.
3. Start one `verifier` per remaining finding, in a fresh context, with the finding and the code only. Drop the findings the verifier refutes.
4. Merge duplicates: two findings about the same line and the same failure are one finding.
5. Present the findings to the reviewer, Important first, then Pre-existing, then Nit. For each: the file and line, the failure scenario, the tag and the verifier's evidence. After them come the findings the verifier answered `unclear`, marked as unverified, with what the verifier said is missing.
6. Discuss them with the reviewer. The reviewer keeps, rewords or drops each one and adds their own remarks.
7. At the end of the conversation, post every kept comment to the pull request in one batch, as one review. Inline comments go on their lines; general remarks go in the review body.
8. Notify the author with one comment on the task on the board (`multica issue comment`), with the link to the review. In this project the owner is both author and reviewer, so this step records the review on the task.

Do not post anything before step 7, and do not post findings the reviewer has not seen.

## Stop

The reviewer ends the review. When they have no remarks left, approve the pull request on their instruction. The author merges.

## Lessons

When a bug is found after merge, the case goes into the evaluation set of the review agents ([chapter 9](https://github.com/object-pl/object-engineering/blob/main/guide/09-after-merge.md)). A change to any of the review agents' files is scored against that set before it is kept.
