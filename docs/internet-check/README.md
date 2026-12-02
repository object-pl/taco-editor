# Taco over the real internet

Evidence of `scripts/internet-check.sh` (and `tests/features/internet.feature`, tagged `@internet`; it runs only
with `TACO_DRIVER=internet` and the variables of the script, so no CI job runs it). Run on 2026-12-02 and 2026-12-03
from LAPTOP-MZ1 (Linux, behind a home router) against a headless node on the company VPS, with the public relays of
the iroh project and a private repository on the company Forgejo as the meeting point of the group. Fake data only
(a demo crate with two tests). IP addresses in the files are replaced by `203.0.113.10` (the VPS) and `192.0.2.1`
(everything else).

## What ran

| Machine | Role |
|---|---|
| LAPTOP-MZ1 | `taco-node` (debug build of this branch) as the announcer and as session host; headless Chromium with the web bundle of the `develop` CI run, served from `127.0.0.1` |
| company VPS | `taco-node` (release build in `rust:1-bookworm`, glibc 2.36, runs on Ubuntu 24.04) as user `taco-test`, in `~/internet-test`; Rust through rustup with the musl target and `rust-lld` because the VPS has no C compiler; rust-analyzer from rustup for the browser run. No firewall rule, proxy entry or service of the VPS was changed for the node: it dials out |
| company Forgejo | a private repository `taco-internet-test` in an own organisation of the company: the project branch, the session refs and `refs/taco/<group>/peers` |

## Results (`results.txt`)

| Check | Result |
|---|---|
| `cargo test` announced on LAPTOP-MZ1, pinned to the VPS node, direct paths allowed | ran on `vps`, exit code 0, 7.0 s from the start of the announcing node to its exit, the test itself 3.1 s; the three `tick` lines arrived over 2.0 s (`tasks-auto.txt` has the arrival time of every line); the connection started on the relay and moved to a direct path to the VPS (`path to ...: direct`) |
| the same with `--paths relay` on LAPTOP-MZ1 (no IP transport) | ran on `vps`, exit code 0, 7.8 s, ticks over 1.9 s, the path stayed `relay` the whole time (`tasks-relay.txt`) |
| session handover through the git remote: node A here has the session of a checkout open, a file changes, A is stopped (it takes the last snapshot and releases the lease), node B on the VPS opens the session on its own checkout | B restored the file, 11.6 s from the release of the lease to the file on the VPS (2.5 s of it from the start of B to `session: open`) (`handover-a.txt`, `handover-b.txt`). Sessions are git refs on the remote: no iroh path is involved, so a relay-only mode does not apply to this check |
| web build in headless Chromium on LAPTOP-MZ1, node on the VPS | paired with the code, opened `src/main.rs`, typed, saved (the file on the VPS had the text), rust-analyzer on the VPS reported 2 problems; 7.3 s from the start of the page to the end (`browser.txt`, `shots/`). Firefox was not run: headless Firefox needs a display for WebGL |
| `refs/taco/<group>/peers` on the git host | 1473 bytes, starts with `age-encryption.org/v1`, no readable relay URL, address or marker (`results.txt`, `peers_ref_*`) |

The relay in all of these is `https://euc1-1.relay.n0.iroh.link/` (the public one the nodes chose). The company relay of
`docs/relay.md` is not exposed, so nothing in this directory went through it.

## Reading the logs

- `path from|to <device>: relay <url>` or `direct <ip:port>` is written by the node when the path a connection sends on
  changes. A call that starts on the relay and later shows `direct` moved after hole punching.
- Lines in `tasks-*.txt` start with the time (seconds since the epoch) at which the line arrived on LAPTOP-MZ1.
- `peer list: published this node's address` and `peer list: 1 other node(s) on the remote` are the peer list on the
  Forgejo repository at work: the nodes had no `peers.txt`.

## Repeating it

```
export VPS_SSH=root@HOST  GIT_REMOTE=https://forgejo.example/org/repo.git  TACO_SESSION_TOKEN=...   # never printed
export VPS_NODE=/path/to/taco-node-for-the-vps   WEB_DIST=/path/to/web/dist
scripts/internet-check.sh install    # once: binary, group, demo crate
scripts/internet-check.sh all        # tasks (auto and relay), handover, browser, peers ref; stops the node on the VPS
scripts/internet-check.sh clean      # removes ~/internet-test on the VPS
```
