# Spike: the session push without a git binary

Date: 2026-11-30. Question from ROADMAP.md (risk "Pushing from Android", decision D2): can a
device without a git binary, the Android tablet, write a session as one atomic conditional push
of several refs under `refs/taco/<group>/...` with `--force-with-lease` semantics?

Answer: yes. `crates/taco-session` has two adapters behind `SessionStore`. `HttpStore` builds
the pack and speaks receive-pack over smart HTTP itself. `GitCliStore` shells out to `git`. Both
pass the same scenario against a local `git http-backend` and against GitHub, and `HttpStore`
ran that scenario on the Galaxy Tab A9+ with no git installed. gitoxide is not used for the
push because it has none.

## What gitoxide supports (gix 0.91.0, gix-protocol 0.69.0, gix-transport 0.63.0)

Versions are the ones `cargo add gix` resolved on 2026-11-30. Sources are the crate sources
from the cargo registry and `crate-status.md` in the gitoxide repository.

| Need | Status | Evidence |
|---|---|---|
| Push, as a feature | Not implemented. | `crate-status.md`: `[ ] push` under `gix`, `[ ] push` under fetch/clone, and the roadmap item "`push` and self-contained clone/fetch over `file://` and `ssh://`" is unchecked. |
| send-pack / receive-pack client plumbing | Not implemented. | `crate-status.md`, section "gix-protocol": `[ ] send-pack / receive-pack client plumbing`. `gix-protocol-0.69.0/src/lib.rs` lists the operations: handshake, ls-refs, fetch. There is no push command. |
| `report-status`, `atomic`, `delete-refs`, push options | Not implemented. | `crate-status.md`: `[ ] report-status, sideband, delete-refs, push-options and atomic pushes`. |
| Expected old values (lease) | Not implemented. | Follows from the above; `[ ] for push` under "matching of references" in gix-refspec. |
| Push refspecs | Parsed only. | `gix-0.91.0/src/remote/access.rs` keeps `push_specs` and parses them with `Operation::Push`. `gix-0.91.0/src/push.rs` has 21 lines: the enum of `push.default` values. |
| Transport for `git-receive-pack` over HTTP | Present, one layer below. | `gix-transport-0.63.0/src/lib.rs` has `Service::ReceivePack`. `client/blocking_io/http/mod.rs` builds `info/refs?service=git-receive-pack`, posts to `git-receive-pack` with `Content-Type: application/x-git-receive-pack-request` and checks the advertisement content type. `WriteMode::Binary` exists for sending a pack. |
| Transport over SSH | Starts an external `ssh` program. | `crate-status.md`: `[x] ssh:// launches service application in a remote shell using ssh`, `[ ] ssh:// without an external ssh binary`. The tablet has no `ssh` program either, so SSH is not an option there with gix. |
| HTTP client | `curl` or `reqwest` feature. | `gix-transport-0.63.0/Cargo.toml`: `http-client-curl`, `http-client-reqwest`. The curl feature needs libcurl built from C for Android; the reqwest feature pulls a larger tree than the one used here. Neither was built for Android in this spike. |

What gix does well and what the git adapter will still need from it: reading objects, building
trees and commits, fetching `refs/taco/*` back. None of it is needed for the write path that
this spike settles. The adapter builds the few objects of a snapshot itself (blob, tree, commit)
and checks them against `git fsck --strict` and `git hash-object` in the tests.

Revisit when `crate-status.md` shows the push items checked. Then `HttpStore` can move to
gix-protocol and the hand-written code in `git/protocol.rs` and `git/pack.rs` goes away; the
tests stay.

## How the adapters work

`HttpStore` (`crates/taco-session/src/git/http.rs`):

1. `GET <url>/info/refs?service=git-receive-pack` gives the refs and the capabilities. The
   write is refused unless the server offers `report-status` and `atomic` (and `delete-refs`
   for a delete). Both `read` and `list` use the same request.
2. One `POST <url>/git-receive-pack` carries the commands, `old new ref` per ref, with the
   capabilities `report-status atomic` on the first one, a flush, and then the pack. `old` is the
   expected value, the zero id for a create. A push that only deletes sends no pack.
3. The pack holds whole objects, deflated, each once. GitHub's index-pack rejects a pack with
   a duplicate object, git's own does not, so the builder removes duplicates. This was found by
   the live run, not by the local one.
4. The answer is judged as a whole: `unpack ok`, an `ok` line for every command and no `ng`
   anywhere. A missing line, a malformed line, a non-200 status and a missing final flush are
   failures. The server enforces the old values, not the client. GitHub reports `ok` for a ref
   it rolled back (the log of 2026-11-30), so a per-ref `ok` next to an `ng` is ignored.
   GitHub also wraps the report in side-band 1 when the unpack fails, although side-band was not
   requested; the parser reads that.
5. After a refusal the adapter reads the refs again. A ref that does not hold its expected value
   gives `StoreError::Conflict(<ref>)`. Anything else, including a failed unpack, gives
   `StoreError::Unavailable`.

`GitCliStore` (`git/cli.rs`) runs `git push --atomic --porcelain <url>` with one
`--force-with-lease=<ref>:<expected>` per ref (an empty expected value means the ref must not
exist) and `<oid>:<ref>` or `:<ref>` as refspecs. Objects are written into a local bare
repository with `git hash-object -w`. Credentials go through `GIT_CONFIG_*` environment
variables, not arguments. With this adapter the stale-value check is made by the git client
before the server is asked; the server enforces it as well.

TLS is rustls with the bundled Mozilla roots (ureq 3, `webpki-roots`), so it needs no system
library. The roots crate is licensed CDLA-Permissive-2.0, which `deny.toml` now allows.

## Results

All runs: the same scenario for both adapters. Create two refs in one push; conditional update
of both; a write with one stale expected value (fails, and neither ref moves); the same write
with the right values afterwards; a non-fast-forward move to an unrelated commit with a lease;
a create over an existing ref (conflict); a delete with one stale value (nothing deleted); a
delete of both.

| Where | Adapter | Result |
|---|---|---|
| Local bare repository served by `git http-backend` (git 2.56 on the Linux laptop, Fedora) | `HttpStore` | pass; `git fsck --strict` of the server repository is clean |
| Same | `GitCliStore` | pass; fsck clean |
| Same, on the Windows laptop (git 2.55) | both | pass |
| Local server with `receive.advertiseAtomic=false` | `HttpStore` | refuses to write: "the server does not offer atomic" |
| GitHub, `object-pl/taco-editor`, refs `refs/taco/spike-<random>/{lease,wip/main}` | `HttpStore`, observed through `git ls-remote` | pass |
| Same | `GitCliStore`, observed through the advertisement | pass |
| Galaxy Tab A9+ (Android 16, aarch64), no git binary, over the home network to the local server | `HttpStore` | pass; server repository fsck clean afterwards |
| The tablet to `https://github.com/...` without credentials | `HttpStore` | TLS handshake and certificate check succeed; the answer is HTTP 401 |

All GitHub refs were deleted at the end of the run (0 refs under `refs/taco/` afterwards). The
commits stay on GitHub as unreachable objects until its garbage collection, as the first log
already noted. Forgejo was not run in this spike; the earlier log covers the `git` client
against Forgejo 16.0.5, and the same hand-built request returned `ng` for all refs there.

Not covered: a server with `receive.denyNonFastForwards` (the adapter sends the move and the
server refuses with `ng`, which is a failed write), pushes of megabytes of objects, a proxy,
SSH remotes, fetching snapshots back (phase 6 will use gix or the same transport for that),
Forgejo with the new adapter.

## Android build

`cargo ndk -t arm64-v8a -P 26 build -p taco-session --release` with NDK 27.2 on the Linux laptop
builds in about 30 s from a clean `target/`, including `ring` (C code). The example binary
`crates/taco-session/examples/push_check.rs` is 3.4 MB, unstripped, and is what ran on the
tablet.

## Recommendation for D2

Keep two adapters behind `SessionStore`, with a change to the wording of D2: the tablet does not
wait for gix. `HttpStore` is the adapter for every device that has no git binary, and it works
today. `GitCliStore` stays for desktop machines, where a user's own credential helpers, proxies
and SSH keys already work through git. The fallback "hand the snapshot to a node" is not needed
for the push.

One consequence for phase 6: authentication. `HttpStore` takes an `Authorization` header from the
caller. The tablet needs a token for the session repository stored in the platform's keystore;
SSH remotes have no equivalent without an SSH client library (russh is Apache-2.0 and is the
candidate if SSH is wanted).
