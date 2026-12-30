#!/usr/bin/env bash
# Taco's own agent with a real model and no device: the agents probe plays the tablet. Meant for the Linux laptop,
# after `AGENT=taco scripts/agents-devices.sh setup` and `... node start` (see docs/agents.md, "Taco agent").
#
#   scripts/agents-taco-check.sh edit NAME   a unit test for `add`: the edit request, Allow once, review, accept
#   scripts/agents-taco-check.sh extra       a command that is allowed, one that is rejected, a cancelled answer
#
# Timings are wall-clock seconds and include the probe's own connection to the node (about a second each).
# The log of a run is kept in docs/agents-check/taco/.
set -u

repo="$(cd "$(dirname "$0")/.." && pwd)"
run="${AGENTS_RUN:-$HOME/agents-ui-run}"
tgt="${CARGO_TARGET_DIR:-$repo/target}"
cd "$repo" || exit 1
P="$tgt/debug/examples/agents_probe --group-dir $run/group-vm"

probe() { $P "$@" 2>&1 | grep -v '^peer line\|^capab\|^shutting\|^node \|^hosting\|^chosen\|^dropped\|^path to'; }
now() { date +%s.%N; }
since() { echo "$(now) - $1" | bc; }
waitfor() { # waitfor SECONDS CMD...: polls until the command succeeds
    local n=$1; shift
    for _ in $(seq 1 "$n"); do "$@" && return 0; sleep 1; done
    return 1
}
has_request() { probe approvals | grep -q '^#'; }
is_idle() { probe list | grep -i "^$1 " | grep -qi idle; }
first_id() { probe approvals | grep -o '^#[0-9]*' | head -1 | tr -d '#'; }

edit() {
    name="${1:?a name for the agent}"
    t0=$(now)
    probe start "$name" taco demo "Add a unit test for the function add in src/lib.rs. Only edit src/lib.rs. Do not run any commands."
    waitfor 120 has_request
    probe approvals
    echo "TIMING start_to_first_request: $(since "$t0")"
    probe allow "$(first_id)"
    waitfor 120 is_idle "$name"
    echo "TIMING start_to_idle: $(since "$t0")"
    echo "== activity"; probe activity "$name"
    echo "== review"; probe review "$name"
    echo "== accept"; probe accept "$name" "Accept the work of $name"
    git -C "$run/demo-crate" log --oneline -3
    cat "$run/demo-crate/src/lib.rs"
}

extra() {
    echo "##### a command: asked, allowed"
    t0=$(now)
    probe start c1 taco demo "Run the command 'cargo --version' and tell me what it prints. Do not edit any file."
    waitfor 120 has_request
    probe approvals
    echo "TIMING start_to_request: $(since "$t0")"
    probe allow "$(first_id)"
    waitfor 120 is_idle c1
    echo "TIMING start_to_idle: $(since "$t0")"
    probe activity c1 | tail -8 | cut -c1-300

    echo "##### a command: rejected"
    probe start c2 taco demo "Run the command 'echo hello > marker.txt' and then tell me if it worked."
    waitfor 120 has_request
    probe approvals
    probe reject "$(first_id)"
    waitfor 120 is_idle c2
    probe activity c2 | tail -6 | cut -c1-400
    echo "marker.txt in the worktree: $(ls "$run/worktrees/demo/c2/marker.txt" 2>&1 | tail -1)"

    echo "##### cancel during a long answer"
    probe start x1 taco demo "Write a very long, detailed essay of at least 3000 words about the history of version control systems. Do not use any tools."
    sleep 6
    probe activity x1 | tail -3 | cut -c1-200
    t3=$(now)
    probe cancel x1
    waitfor 60 is_idle x1
    echo "TIMING cancel_to_idle: $(since "$t3")"
    probe activity x1 | tail -3 | cut -c1-200
    probe list
}

case "${1:-}" in
edit) shift; edit "$@" ;;
extra) extra ;;
*) sed -n 2,9p "$0"; exit 2 ;;
esac
