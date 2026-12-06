# The internet check through the company relay

The checks of `docs/internet-check/` repeated on 2026-12-03 with `https://taco-relay.object.pl/` (`docs/relay.md`, "The company
relay") on both sides instead of the public relays of the iroh project. Same machines: the Linux laptop (behind a home router),
a headless node on the company VPS, headless Chromium, the Galaxy Tab A9+, and a throw-away private repository on the company
Forgejo as the meeting point (created under a bot account with a token limited to `write:repository` and `write:user`; the
repository and the token were deleted afterwards). IP addresses are replaced by `203.0.113.10` (the VPS) and `192.0.2.1` (everything
else). The node on the Linux laptop was a debug build of `develop` at `a6cfa9e`; the tablet ran `0.0.0-preview.20261203.12`, which has the
peer list without `git`, so the tablet and the VPS found each other through `refs/taco/<group>/peers` and no `peers.txt` was written.

| Check | Company relay | Public relays (`../README.md`) |
|---|---|---|
| `cargo test` from the Linux laptop on the VPS node, direct paths allowed (`tasks-auto.txt`) | exit 0, 9.8 s (test 4.2 s); `path ...: relay relay:https://taco-relay.object.pl/` then `direct` 0.2 s later | 9.2 s (6.9 to 9.2 over seven runs), moved to direct |
| the same with `--paths relay` (`tasks-relay.txt`) | exit 0, 10.6 s (test 3.3 s); path `relay` throughout; the output arrived over 2.0 s, line by line | 8.7 s (7.8 to 10.1) |
| session handover, node A here, node B on the VPS (`handover-a.txt`, `handover-b.txt`) | 21.2 s from the release to the file on the VPS, 4.6 s of it from the start of B to `session: open` | 9.6 s, 2.0 s |
| headless Chromium, node on the VPS (`browser.txt`, `shots/`) | paired, typed, saved, 2 problems from rust-analyzer; 11.4 s; the VPS node logged `path from <browser>: relay relay:https://taco-relay.object.pl/` | 8.7 s |
| tablet, `cargo test` from "Run all", relay as the file `relay` (`tablet/tablet-file-*`) | ran on `vps`, exit 0, 15.4 s from the tap, path `direct` after `relay` | 15.3 s |
| tablet, relay as `network.relay` in `machine.toml`, no file (`tablet/tablet-setting-*`) | ran on `vps`, exit 0, 18.8 s; the first attempt got "not run: no node ran the task" 7.5 s after the tap because the VPS node, started seconds before, had not yet read the tablet's address; the second attempt passed | n/a |
| tablet and the Linux laptop session handover (`tablet/tablet-handover-*`) | the Linux laptop to tablet 17.5 s, tablet to the Linux laptop 4.5 s | 16.6 s, 7.6 s |
| `refs/taco/<group>/peers` | 949 bytes of age ciphertext, no readable address | 1572 bytes |

Reading the numbers: the paths and the task times match those through the public relay, and the first ten seconds of a
connection are dominated by the start of the node and the git fetches, not by the relay. The handover is about twice as slow as
on 2026-12-02. It does not use iroh (the lease and the snapshots are refs on the git remote), and this run was a single one; the
cause was not traced (the Forgejo and the VPS were not otherwise idle). Every figure is one run.

QUIC address discovery: the first line of `tasks-auto.txt` is the peer line of the node on the Linux laptop with `relay=https://taco-relay.object.pl/`
and three addresses. One is a LAN address (port 33242), the second a public address with another port
(`:38057`), which is what the relay's QUIC service reported; the third an overlay address of the laptop. The call then moved
from `relay` to `direct ip:203.0.113.10:...` in auto mode, which needs a public address on both sides.

Relay log (`journalctl -u taco-relay`, read-only): no restarts (`NRestarts=0`) and no error during the runs other than
`failed to handle connection error=Connection did not reach established state within timeout`, 17 times in 20 minutes at
irregular intervals, also before the first run. These are connections to the HTTPS port that were closed before the
WebSocket upgrade finished; their source was not identified (probes or scanners are the likely cause).
