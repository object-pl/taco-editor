#!/usr/bin/env bash
# Local checks before a pull request, run by the pre-PR review skill (guide chapter 7).
# From the object-engineering template at 4ab2d1e. CHECKS are the commands of the jobs in
# .github/workflows/ci.yml that run on a pull request and can run on a Linux machine; a change
# to ci.yml changes this list too. Left out: the Windows job (the same cargo test commands on
# Windows), the Android job (Android SDK, NDK and Java 21) and the mutation tests (only on
# pull requests to main, up to three hours; run `bash scripts/mutants-pr.sh <base>` by hand).
#
# Usage: tools/pre-pr-checks.sh <merge base> <output folder>
# Writes <output folder>/checks.txt with one block per check and the full log of each
# check to <output folder>/logs/. Exit code 0 when every check passed, 1 otherwise.
# PRE_PR_SKIP is a regular expression of check names to skip on this machine, for example
# PRE_PR_SKIP="web bundle" where the wasm32 target is not installed. Skipped checks are
# listed as skipped.
set -u

base=$1
out=$2
mkdir -p "$out/logs"
report="$out/checks.txt"
: > "$report"

# name|command. CI sets RUSTFLAGS="-D warnings" for every job. Here the lint check passes
# -D warnings to clippy instead, which fails on the same warnings in the workspace crates
# without rebuilding the host artifacts that the sessions share in one target directory;
# the wasm32 build of the web bundle has its own artifacts and gets RUSTFLAGS as in CI.
# Semgrep and gitleaks run git inside the container. In a linked worktree, where every Taco
# session runs, .git is a file pointing into the main clone's git folder, so that folder is
# mounted too, at its own path; :z relabels both mounts where SELinux is on.
git_common=$(git rev-parse --path-format=absolute --git-common-dir)
CHECKS=(
  "format|cargo fmt --all --check"
  "lockfile|cargo metadata --locked --format-version 1 > /dev/null"
  "lint|cargo clippy --workspace --all-targets -- -D warnings"
  "tests|cargo test --workspace"
  "acceptance loopback|TACO_DRIVER=loopback cargo test -p taco-acceptance --test acceptance"
  "dependencies and licences|cargo deny --all-features check"
  "semgrep|docker run --rm -v \"\$PWD:/src:z\" -v \"$git_common:$git_common:z\" -w /src semgrep/semgrep sh -c 'git config --global --add safe.directory \"*\" && semgrep scan --config p/rust --severity ERROR --error --metrics=off --baseline-commit $base'"
  "secrets|docker run --rm -v \"\$PWD:/repo:z\" -v \"$git_common:$git_common:z\" -w /repo ghcr.io/gitleaks/gitleaks:latest git /repo --log-opts=\"$base..HEAD\" --redact"
  "web bundle|RUSTFLAGS='-D warnings' scripts/build-web.sh"
)
TASK_ID='[A-Z]+-[0-9]+|#[0-9]+'         # TACO-123 on the board, #123 on GitHub
MAX_ADDED_BYTES=$((1024 * 1024))        # added files above this size are reported
FORBIDDEN='(^|/)(\.env[^/]*|[^/]*\.local\.[^/]*|[^/]*\.(log|dump|zip|7z)|\.DS_Store|Thumbs\.db|\.idea/.*)$'

failed=0
for entry in "${CHECKS[@]}"; do
  name=${entry%%|*}
  cmd=${entry#*|}
  if [ -n "${PRE_PR_SKIP:-}" ] && [[ "$name" =~ $PRE_PR_SKIP ]]; then
    printf '## %s: skipped (PRE_PR_SKIP)\n\n' "$name" >> "$report"
    continue
  fi
  log="$out/logs/${name// /-}.log"
  bash -c "$cmd" > "$log" 2>&1
  rc=$?
  if [ $rc -eq 0 ]; then status=passed; else status="failed (exit $rc)"; failed=1; fi
  {
    echo "## $name: $status"
    echo "command: $cmd"
    if [ $rc -ne 0 ]; then echo "last lines:"; tail -n 40 "$log"; fi
    echo
  } >> "$report"
done

# Hygiene on what the branch adds, compared with the merge base.
hygiene=$(
  # [T]ODO and [F]IXME keep this script from matching its own pattern; the script is also excluded.
  git diff -U0 --relative "$base" -- . ":(exclude)tools/pre-pr-checks.sh" | grep -E '^\+' | grep -vE '^\+\+\+ (a/|b/|/dev/null)' \
    | grep -P "\b(?:[T]ODO|[F]IXME)\b(?!\((?:$TASK_ID)\))" \
    | sed 's/^/TODO without a task number: /'
  git diff --name-only --relative --diff-filter=A "$base" -- . | grep -E "$FORBIDDEN" \
    | sed 's/^/file that does not belong in the repository: /'
  git diff --name-only --relative --diff-filter=A "$base" -- . | while read -r f; do
    [ -f "$f" ] && [ "$(wc -c < "$f")" -gt "$MAX_ADDED_BYTES" ] && echo "added file over 1 MB: $f"
  done
  git ls-files --others --exclude-standard -- . | sed 's/^/untracked file, not in the review: /'
)
if [ -n "$hygiene" ]; then
  { echo "## hygiene: findings"; echo "$hygiene"; echo; } >> "$report"
else
  echo "## hygiene: passed" >> "$report"
fi

exit $failed
