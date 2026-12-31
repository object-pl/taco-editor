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

# The Windows API calls of taco-fs. On another system the compiler skips the whole file, so no test
# there can notice a mutation in it. Its own tests run in the Windows job. Nothing else is left out.
windows_only=crates/taco-fs/src/imp/windows.rs
exclude=()
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) ;;
  *)
    if ! grep -qx '#!\[cfg(windows)\]' "$windows_only"; then
      echo "$windows_only is no longer for Windows alone; it must not be left out." >&2
      exit 1
    fi
    exclude=(--exclude "$windows_only")
    ;;
esac

# Results of an earlier run must not count for this one.
rm -rf mutants.out mutants.out.old
# cargo-mutants exits 0 when every mutant is caught, 2 when some are missed and 3 on
# timeouts; the threshold below decides those cases. Any other code (1: usage error,
# 4: the tests fail even without a mutation) means the tool did not measure anything.
set +e
cargo mutants --in-diff mutants-pr.diff --no-shuffle ${exclude[@]+"${exclude[@]}"} 2>&1 | tee mutants-pr.log
rc=${PIPESTATUS[0]}
set -e
case "$rc" in
  0|2|3) ;;
  *) echo "cargo-mutants failed with exit code $rc; see mutants-pr.log." >&2; exit 1 ;;
esac

python3 - "$threshold" <<'PY'
import json, os, sys
threshold = float(sys.argv[1])
if not os.path.exists("mutants.out/outcomes.json"):
    # A diff that touches only test code gives cargo-mutants nothing to mutate.
    if "No mutants to filter" in open("mutants-pr.log", encoding="utf-8", errors="replace").read():
        print("No mutants in the changed code.")
        sys.exit(0)
    print("cargo-mutants wrote no outcomes.json; see mutants-pr.log.", file=sys.stderr)
    sys.exit(1)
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
