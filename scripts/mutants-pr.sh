#!/usr/bin/env bash
# Mutation tests on the Rust source a branch changes, with the threshold from the
# test suite page on the project wiki (70 %). Used by CI on pull requests and
# runnable locally:  bash scripts/mutants-pr.sh [base]   (default base: origin/develop)
set -euo pipefail
cd "$(dirname "$0")/.."
base="${1:-origin/develop}"
threshold="${MUTANTS_THRESHOLD:-70}"

git diff "$base"...HEAD -- '*.rs' ':(exclude)tests/**' ':(exclude)**/tests/**' > mutants-pr.diff
if [ ! -s mutants-pr.diff ]; then
  echo "No changed Rust source files; mutation tests skipped."
  exit 0
fi

# cargo-mutants exits non-zero when any mutant survives; the threshold decides instead.
cargo mutants --in-diff mutants-pr.diff --no-shuffle || true

python3 - "$threshold" <<'PY'
import json, os, sys
threshold = float(sys.argv[1])
# A diff that only touches test code inside source files gives cargo-mutants nothing
# to mutate; it then prints "No mutants to filter" and writes no outcomes file.
if not os.path.exists("mutants.out/outcomes.json"):
    print("No mutants in the changed code.")
    sys.exit(0)
outcomes = json.load(open("mutants.out/outcomes.json"))
caught = outcomes.get("caught", 0)
missed = outcomes.get("missed", 0)
timeout = outcomes.get("timeout", 0)
total = caught + missed + timeout
if total == 0:
    print("No viable mutants in the changed code.")
    sys.exit(0)
score = 100.0 * (caught + timeout) / total
print(f"Mutation score {score:.1f} % ({caught} caught, {timeout} timed out, {missed} missed); threshold {threshold:.0f} %.")
if missed:
    print("Missed mutants are listed in mutants.out/missed.txt.")
sys.exit(0 if score >= threshold else 1)
PY
