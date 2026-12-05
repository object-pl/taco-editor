#!/usr/bin/env bash
# Copies the staged agent configuration from agent-config/ into .claude/.
# Run by the owner after reviewing agent-config/ (see agent-config/README.md).
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .claude/agents
cp agent-config/settings.json .claude/settings.json
cp agent-config/test-agent.settings.json .claude/test-agent.settings.json
cp agent-config/agents/*.md .claude/agents/
echo "Installed agent configuration into .claude/"
