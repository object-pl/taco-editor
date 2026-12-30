# Agent configuration, staged

These files define what the project's agents may do. They are staged here because changing an agent's permissions is a security change that the owner reviews and installs; agents do not write to `.claude/` themselves.

Install after review:

```
bash scripts/install-agent-config.sh
```

| File | Installed as | Purpose |
|---|---|---|
| `settings.json` | `.claude/settings.json` | Project permissions: ask before pushes, GitHub posts, installs and changes to agent configuration |
| `test-agent.settings.json` | `.claude/test-agent.settings.json` | The test agent's session: no reading of the source folders |
| `agents/test-agent.md` | `.claude/agents/test-agent.md` | Runs in its own session: `claude --agent test-agent --settings .claude/test-agent.settings.json` |
| `agents/review.md` | `.claude/agents/review.md` | Second pass of a review, as the main agent: `claude --agent review` |
| `agents/reviewer-*.md`, `agents/verifier.md` | `.claude/agents/` | Subagents started by `review` and by `/pre-pr-review` |
| `skills/pre-pr-review/SKILL.md` | `.claude/skills/pre-pr-review/SKILL.md` | `/pre-pr-review` before a pull request: runs `tools/pre-pr-checks.sh`, the review agents and the verifier, and writes a report to `.review/` |

The source of these files is https://github.com/object-pl/object-engineering/tree/main/templates, at commit 4ab2d1e.
