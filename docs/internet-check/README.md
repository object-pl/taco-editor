# Taco over the real internet

Evidence of `scripts/internet-check.sh` and `tests/features/internet.feature` (tagged `@internet`; it runs only with
`TACO_DRIVER=internet` and the variables of the script, so no CI job runs it). Run on 2026-12-02 and 2026-12-03 from
the Linux laptop (behind a home router) and the Galaxy Tab A9+ (Wi-Fi of the same router) against a headless node on the
company VPS, with the public relays of the iroh project and a private repository on the company Forgejo as the meeting
point of the group. Fake data only (a demo crate with two tests). IP addresses in the files are replaced by `203.0.113.10`
(the VPS) and `192.0.2.1` (everything else).

## What ran

| Machine | Role |
|---|---|
| Linux laptop | `taco-node` (debug build of the branch) as announcer and session host; headless Chromium with the web bundle of the CI run of `develop`, served from `127.0.0.1` |
| Galaxy Tab A9+ | the Taco app of the preview build `0.0.0-preview.20261203.11` (release signed, installed after `adb uninstall` of the debug-signed one); driven through its accessibility tree (`scripts/tablet-ui.py`) |
| company VPS | `taco-node` (release build in `rust:1-bookworm`, runs on Ubuntu 24.04) as the user `taco-test` in `~/internet-test`; Rust through rustup with the musl target and `rust-lld` because the VPS has no C compiler; rust-analyzer from rustup for the browser run. No firewall rule, proxy entry or service of the VPS was changed for the node: it dials out |
| company Forgejo | a private repository `taco-internet-test` in an own organisation of the company: the project branch, the session refs and `refs/taco/<group>/peers` |

## Results

All numbers are seconds. Runs differ by a second or two; the table gives the run in `results.txt` and the range of the runs
made on the way.

| Check | Result |
|---|---|
| `cargo test` announced on the Linux laptop, pinned to the VPS node, direct paths allowed (`tasks-auto.txt`; every line carries the time it arrived) | ran on `vps`, exit code 0; 9.2 from the start of the announcing node to its exit (range over seven runs 6.9 to 9.2), the test itself 3.2; the connection started on the relay and moved to a direct path to the VPS (`path to ...: direct`) |
| the same with `--paths relay` on the Linux laptop, which has no IP transport then (`tasks-relay.txt`) | ran on `vps`, exit code 0; 8.7 (range over four runs 7.8 to 10.1); the path stayed `relay` the whole time. In this run the connection back from the VPS came up 3.6 s after the award, so the output of the test arrived at once at the end; in the other three runs it arrived over about 2 s |
| `cargo test` started by a tap on "Run all" in the Taco app on the tablet, `session.remote` the https remote with the token in a file (`session.token_file`), the other node the one on the VPS (`tablet/`) | the app announced, the VPS node ran it: "cargo test: exit code 0 after 3.0 s on vps", "2 passed, 0 failed, on vps"; 15.3 from the tap to the end (the first "running" status 7.4 after the tap, snapshot push included); `tablet/tablet-3-tasks-panel.png` shows the output and the "why here" record (`vps` chosen, `tablet` excluded from running tasks); the path was relay, then direct |
| session handover through the git remote, node A here and node B on the VPS (`handover-a.txt`, `handover-b.txt`) | A opened the session, a file changed, A stopped (last snapshot, lease released); B restored the file; 9.6 from the release to the file on the VPS (2.0 of it from the start of B to `session: open`) |
| session handover between the Linux laptop and the tablet over the https remote (`tablet/tablet-https-ho-results.txt`) | Linux laptop to tablet: the file written on the Linux laptop was on the tablet 16.6 after the lease was released here (app start and pushing the files of the check included); tablet to the Linux laptop: text typed and saved in the app, "Session: Release session" from the palette, the file on the Linux laptop had it 7.6 after the release (`tablet/tablet-5-*.png` to `tablet-7-*.png`) |
| web build in headless Chromium on the Linux laptop, node on the VPS (`browser.txt`, `shots/`) | paired with the code, opened `src/main.rs`, typed, saved (the file on the VPS had the text), rust-analyzer on the VPS reported 2 problems; 8.7 for the whole run. Firefox was not run: headless Firefox needs a display for WebGL and a container with Xvfb hung on the laptop |
| `refs/taco/<group>/peers` on the git host (`results.txt`, `peers-ref-head.txt`) | 1572 bytes, starts with `age-encryption.org/v1`, no readable relay URL, address or marker |

`tablet-tunnel/` holds the same tablet checks with the session remote on `http://127.0.0.1:9431/` of the Linux laptop, reached by the
tablet through `adb reverse` and by the VPS through `ssh -R` (`TABLET_TUNNEL=1`); they ran first, with the earlier preview build,
and need no token.

The relay in all of these is `https://euc1-1.relay.n0.iroh.link/` (the public one the nodes chose). The same checks through the company relay of
`docs/relay.md` are in `company-relay/`.

## What the runs found

- The node inside the Android app could not read or publish the peer list: `peer list: session store unavailable: cannot run git`
  (`tablet/tablet-node.log`). The peer list used the `git` binary, which a tablet does not have. Fixed in the change that adds this
  directory (`PeerRemote` uses smart HTTP without `git`, tested against `git http-backend` and across both adapters); the preview
  build above does not have the fix, so the tablet and the VPS got each other's relay from `peers.txt`
  (`scripts/internet-check.sh` default; `TABLET_PEERS=list` leaves the files out once an app with the fix is installed).
- Session handover does not use iroh: the lease and the snapshots are refs on the git remote. The relay-only mode applies to the
  task, gossip and editor paths.
- Key events from `adb shell input keycombination` reach the app only after a touch on a menu; the script taps `View` and sends
  Escape first. Enter in the palette goes to the on-screen keyboard, so the row is tapped.

## Reading the logs

- `path from|to <device>: relay <url>` or `direct <ip:port>` is written by the node when the path a connection sends on changes. A
  call that starts on the relay and later shows `direct` moved after hole punching.
- Lines in `tasks-*.txt` start with the time (seconds since the epoch) at which the line arrived on the Linux laptop.
- `peer list: published this node's address` and `peer list: 1 other node(s) on the remote` are the peer list on the Forgejo
  repository at work: the Linux laptop had no `peers.txt` and found the VPS node there.
- `windows-vm-cargo-test.txt` is the output of `scripts/windows-vm-cargo-test.sh` run on 2026-12-03 (loopback URLs through `ssh -R`).

## Repeating it

```
export VPS_SSH=root@HOST  GIT_REMOTE=https://forgejo.example/org/repo.git  TACO_SESSION_TOKEN=...   # never printed
export VPS_NODE=/path/to/taco-node-for-the-vps   WEB_DIST=/path/to/web/dist
scripts/internet-check.sh install          # once: binary, group, demo crate, the tablet's identity
scripts/internet-check.sh all              # tasks (auto and relay), handover, browser, peers ref; stops the node on the VPS
scripts/internet-check.sh tablet           # the tablet on adb: cargo test from the app, runs on the VPS
scripts/internet-check.sh tablet-handover  # handover between this machine and the tablet, both ways
scripts/internet-check.sh clean            # removes ~/internet-test on the VPS
```
