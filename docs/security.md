# Encryption between machines

Taco moves bytes between machines on a handful of paths. This page lists each one, says what
protects it and what does not, and names the test that records the traffic. The rule behind
it: project content, keys, credentials, commands and task output do not cross a network
unencrypted, and the machine on the other end is checked before it is answered.

The checks are in `tests/features/encrypted_traffic.feature` (cucumber, run by
`cargo test -p taco-acceptance --test acceptance`). A scenario plants a marker string in what
is sent, puts a recording proxy in the path and looks for the marker in the recording. A
control scenario sends the marker as plain text through the same kind of proxy and finds it,
so an empty result is not an artefact of the proxy.

## Paths

| Path | Protection | Peer check |
|------|------------|------------|
| Node to node and device to device (`taco-net`): tasks, task output, gossip, bids, language servers, agents, the working tree for the browser | iroh: QUIC with TLS 1.3, the device key is the endpoint key | The TLS handshake proves the remote device key. A server answers only keys that are in the signed device list, checked on the connection and again on every request. When the list changes, a node closes at once every connection it holds with a key the list no longer admits (see Removing a device). A caller dials a device id; another key at that address fails the handshake. |
| Relay (iroh relay: the public ones, or one of your own, see Relay below) | The relay forwards QUIC packets of end-to-end encrypted connections. It sees device ids, packet sizes and timing, not content. Relay URLs may be `http://`; nothing but QUIC packets crosses them. | As above, end to end. |
| Peer list (`refs/taco/<group>/peers` on the session or peers remote) | The blob is age ciphertext for the devices the group admits when it is written (the format of the session document). The git host holds ciphertext: it does not see relay URLs, IP addresses or ports, only the size of the blob and the time of each push. | Every record is signed with the device key inside the encryption; a reader decrypts with its own key and keeps the records that verify against the signed device list. A blob in the plain encoding of earlier versions is still read, and the next publish replaces it. |
| Member lists (`refs/taco/<group>/members` on the session or peers remote) | None: the lists are in clear. They hold device ids, who added each device and the browser mark, no name, address or secret. | Each list is signed with the recovery key, whose public key is the group id; a reader takes only lists that verify. The git host can withhold or roll back the ref, not forge it. |
| Pairing in the editor and the tray through a relay (`taco-pair` `pair` and `net`, iroh, `taco/pair-sealed/1`); the default | QUIC with TLS 1.3 to an endpoint the introducer starts for this one code, and inside it the same sealed frames as on the local network. The grant holds the group state and no secret. | The joining device dials the endpoint key the code names (`node=`), so another endpoint fails the handshake. The frames are checked as on the local network. |
| Pairing in the editor and the tray on the local network (`taco-pair` `pair`, TCP), next to the relay | Every frame is sealed with XChaCha20-Poly1305 under keys derived from the token in the code (`taco_identity::pairchannel`). The grant holds the group state and no secret. | A frame not sealed with the code's key gets no answer and does not use up the code. The joiner accepts only an answer sealed with the same key. |
| Pairing a browser (`taco-net` `join`, `taco/pair/1`, the code in `pair.code` of `taco-node`) | The QUIC connection to the node. The browser dials the node's device id from the code. | The node is authenticated by its key. The browser proves it saw the code with the one-time token inside the encrypted connection. |
| Session remote (`session.remote`, smart HTTP and `git` CLI) | `https://`, `ssh://` and `user@host:path` are the transport. `http://` is accepted for a loopback address only. | The server's certificate or SSH host key, as for any git remote. |
| Snapshot fetch by a node (`git fetch` of a task's snapshot) | The same rule as the session remote, applied to the remote a task names. | As above. |
| Web bundle server (`taco-node --web-listen`) | None: plain `http://`. It serves only files of the built bundle. | None. |
| Automation endpoint (`taco-automation`, tests and tooling) | Loopback only, with a token. | Token; a non-loopback address is refused at bind. |
| Model endpoint of `taco-agent` (`--endpoint`, from `machine.toml`) | What the URL says: `https://` is TLS, `http://` is plain text, as a vLLM or Ollama on the home network is. A key travels in a header of that connection only. The agent contacts no other address and ignores proxy settings. | The server's certificate for `https://`; none for `http://`. Use plain `http://` on a trusted network or through an SSH forward. |

### Pairing in the editor and the tray

"Pair a device" serves its code on two paths at once, and "Join a group" tries both at once and keeps
the first grant:

- Through the relay. While the code is shown, the introducer runs an iroh endpoint with a key made for
  this code (not the device key: the device's node can be on the same relay, and a relay keeps one
  client per key). The endpoint is attached to the relay of the device's settings (`network.relay`, the
  file `relay` of the node's folder, `public` without either), and the code names its key (`node=`), the
  relay (`relay=`) and up to four of its IP addresses (`addr=`). The joining device dials it from an
  endpoint with a throwaway key, through the relay in the code, and moves to a direct path when the
  network allows. Nothing listens on a port of the introducer, so it needs no firewall rule. This is
  the default path, and the one a tablet away from home takes.
- On the local network, over TCP (`lan=` in the code), for two devices on one network without the
  internet. The port listens on all interfaces, and a firewall of the introducer has to let it in: on
  Windows a rule for the profile of the network (Private, Public). Without it this path fails and the
  relay path still pairs.

The endpoint and the port are open only while the code is shown: they close when a device has joined,
when the code expires and when the window is closed. A path that cannot start (no relay setting that
parses, a port that cannot be bound) is left out of the code; only when neither starts is there no
code. When neither path reaches the introducer, the joining device says what to check (both devices
online, the code still shown and not expired, the firewall of the introducer for the local network)
and lists each path with its error below. A code of an earlier version (`taco-pair:1:` with `lan=`
alone) still pairs over the local network, and an earlier joining device reads `lan=` of a new code.

On both paths the frames are the same and the introducer answers them through one exchange, one
request at a time. A joining device that reaches it both ways is added once; the slower path is told
that the code was used.

The pairing code carries a 256-bit random token, the group id and the introducer's device id.
Both sides derive the keys of the frames from them, so the exchange is encrypted and
authenticated without certificates and without a key exchange, on the local network as through
the relay (where the QUIC connection is a second layer). The token is a pre-shared key
with enough entropy that nothing can be guessed offline, which is why no password-based
exchange is used.

- The request key and the answer key differ, and the answer key also depends on the nonce of
  the request it answers. A recorded answer cannot be played against another request.
- A listener that was not shown the code, or a client that was not given it, cannot produce a
  frame the other side opens. The introducer closes such a connection without an answer.
- There is no forward secrecy. Someone who recorded the exchange and later photographs the
  code can read the request (device name, device id) and the signed group state. The grant
  carries no secret: there is no group key.
- A code works once and expires after 300 seconds (the `CODE_TTL_SECS` of `taco-app`).
- The port listens on all interfaces while a code is shown, unless the code names a loopback
  address. A device on the network can open connections and hold the single accept loop for the
  read timeout (10 seconds) at a time; this delays a pairing and gives no access. The relay path
  goes on meanwhile.
- The endpoint of the relay path answers anyone who knows its key, which only the code names. A
  request it cannot open gets an error and leaves the code usable, as on the local network. The
  relay sees the throwaway keys of both endpoints and the size and timing of the exchange.
- A code that names a loopback address (tests, one machine) opens no port to the network and starts
  no relay path. A device whose relay setting is `none` starts no relay path either; the tests of the
  editor pair that way, so they reach neither a public relay nor the internet.

### Session remote

A snapshot is the project's files as plain git objects: a node must be able to `git fetch` a
commit and check it out, and a git server must be able to store it. The session code does not
encrypt them. The session document (open tabs, carets, unsaved text) is encrypted to the
devices of the group. The remote and the token (sent as an `Authorization` header) are
therefore protected by the transport, and the code refuses to use a remote that has none.

Decision: refuse, do not encrypt. Encrypting each blob before the push would make the remote a
store of ciphertext, but nodes fetch snapshots with plain `git fetch`, the remote's own tools
(web view, diff, history) would stop working, and objects would no longer dedupe by content.
That is a different design and belongs to a later stage; until then the remote is trusted with
the code, as a git host always is, and the connection to it must be encrypted.

`taco_session::git::check_remote_url` decides, before any byte is sent:

- accepted: `https://`, `ssh://`, `git+ssh://`, `user@host:path`, `host:path`, `file://`, paths on
  this machine, and `http://` to `localhost`, `127.0.0.0/8` or `::1`;
- refused with a message that names `https` and an SSH tunnel: `http://` to any other host,
  `git://`, `ftp://` and any other scheme;
- refused: `ext::program` and `helper::address`. The URL of a task comes from another device of
  the group, so it must not be able to choose a program to run.

The check runs in `GitCliStore::new` and on every request of `HttpStore`, and `taco-node` runs it
on the remote of a task before `git fetch` and `git ls-remote`. A remote on plain `http://` to
another machine, for instance a git server on a LAN address, now needs an SSH tunnel to a
loopback port or an https front end. For an `https://` remote the smart HTTP client accepts no
redirect to `http://`. The `git` binary follows redirects by its own rules.

### Peer list

`refs/taco/<group>/peers` holds one blob: the signed records of the devices (relay URL, IP
addresses and ports of each), encrypted with age to every device the group admits at the time of
writing. Each node publishes its own record every two minutes and reads the list every five
seconds. A publish decrypts the current blob, replaces the node's own record, encrypts the list
again to the devices of the signed list as it is now, and updates the ref conditionally; a device
removed later cannot read what was written after its removal.

What the git host sees: that the ref exists, the size of the blob (862 bytes in the internet check: three devices, two records) and when it
changes. Whoever can write to the remote can still delete the ref or replace
it with a blob of their own. Such a blob is encrypted to some other set of devices, a member
cannot read it and sees an empty list, and the next publish of any member puts the list back;
a blob a member can read but that holds records signed by non-members loses those records.

The signature is inside the encryption and is checked after decryption
(`PeerList::from_stored`), so reading the list proves that each address was published by an
admitted device. A device that joined after the last publish is not a recipient of the blob on
the remote yet; it reads an empty list until another node publishes again (within two minutes)
and the `peers.txt` bootstrap works in the meantime.

Migration: a blob that is not age ciphertext (written by a version before 2026-12-02) is read as
before and the first publish of a new version replaces it. This reading of plain blobs stays for
one version; after it the node will refuse a plain blob. The scenario "The peer list on the git
remote holds no address in clear" of `tests/features/encrypted_traffic.feature` reads the blob of
the ref with `git cat-file` and looks for the marker, the relay URL and the IP addresses (as text
and as bytes), with the same list unencrypted as the control.

### Removing a device

Removing a device takes the recovery code of the group (see Membership signed by device keys and the
recovery key below). In the Group panel the person selects the device's row and presses "Remove {name}
from group..." ("Remove tablet from group..."; the palette command is "Group: Remove the selected device
from the group"). On a node without a window the command is `taco-node group remove NAME|ID --group-dir
DIR`, and `taco-node group list` prints the names, the ids and the devices removed so far. Both name what
leaves and ask for the code. The editor or the command signs the member list of the next epoch with the
key derived from the code and hands it to the writer of the folder, the running node when there is one;
the node never sees the code. A device does not remove itself: it leaves ("Leave this group"), which
deletes its own membership files and tells nobody.

The list travels like every change of membership: in the hello the nodes exchange, merged by each node
that hears it and saved to its `group.state`, and through `refs/taco/<group>/members` on the remote.
After a change the node gossips at the active pace for 30 seconds, so the other devices that are online
have it within seconds. A device that is offline takes it over when it next talks to a device that has
it or reads the remote. From the moment a node has the list:

- It refuses the removed key on a new connection and on each request of an open one, and it closes the
  connections it holds with that key, served and called, at once (code 403, reason `removed from the
  group`). A shell, a language server, an agent stream or the output of a task in progress ends there.
  Checked by `removing_a_device_ends_its_request_in_progress_at_once` (`taco-net`, `two_endpoints.rs`).
- It sends the removed device nothing: no gossip, no hello, no announcement, award, task output or report
  (`ContractNet::call`), and it forgets what that device last said in gossip, so no task or language
  server is placed on it and the panel does not list it.
- It publishes the peer list again at once, encrypted to the devices it admits now. Until this change a
  node encrypted the list to the device list it had when it started, so a device removed while the node
  ran could read the addresses written after its removal until the node restarted.
- Session documents (the node's and the editor's) are encrypted to the members of the current list, and
  a lease or a snapshot signed by the removed key no longer verifies.

`a_removal_reaches_a_third_device_the_removed_one_is_refused_and_pairs_again` (`apps/taco-node/tests/group_remove.rs`)
removes a device on one of three nodes and checks that the third node saves the list, that both nodes
refuse the removed key, and that the same machine pairs again.

What the removed device still has:

- Everything it received before the removal: the files and snapshots it fetched, and the session documents
  and peer lists it decrypted. Taco cannot take any of this back. It holds no secret of the group: there is
  no group key, and no device holds the recovery key.
- Access to the session remote, if its git credentials work there: the remote is a git server with its own
  accounts, and the snapshots on it are plain git objects (see Session remote). Change the token of the
  remote when the device is lost.
- A device that has not heard of the removal yet (offline at the time) still admits it, until it gets the
  list from a member or from the remote.

A removed device can sign `Add` entries with its own key, but a device outside the list is not a member, so
its entries are dropped before their signatures are checked. What it added before the removal is described
under What a stolen device can do before the code is typed.

A removed machine comes back only with a new key. "Join a group" on it, after "Leave this group", is
refused under the old key (`device was removed from the group`) and asks once more under a new key with
the same code: a refused request leaves the code usable. The introducer adds it as a new device, and the
pairing dialog names the earlier entry of the same machine, which stays until the code removes it.

### Relay

The relay (the public ones of the iroh project, or one of your own) carries QUIC packets of connections that
are encrypted end to end between two device keys. The relay can see which device ids connect to it and
which pairs talk, how many bytes and when. It cannot read or change content: a device that does not hold
the key of the dialed device fails the TLS handshake. The recording in `encrypted_traffic.feature` shows
the relay's side: the proxy in front of a relay that runs on plain `http://` carries the HTTP request of the
relay protocol and encrypted packets, and no marker.

A relay of your own changes who sees the metadata. How to run one (`iroh-relay` 1.5.0, TLS, QUIC address
discovery, a list of allowed devices, limits per client) and how Taco is pointed at it (`--relay`, the file
`relay` in the group directory) is in [`relay.md`](relay.md). The default stays the public relays.
A relay that allows everyone costs the operator bandwidth, so the recipe sets limits per client and
describes the allowlist.

Over the real internet (2026-12-02, `docs/internet-check/`): with the public relays, both ends of a call
reach each other through a relay first and move to a direct path when the network allows it
(the log line `path to <device>: relay ...` is followed by `path to <device>: direct ...`); with
`--paths relay` on one side, the node has no IP transport and the whole run stays on the relay.

### Web bundle server

`--web-listen` serves the files of `web/dist` (the wasm, the script and the fonts) and nothing
else: the path is checked against `..`, dot files, backslashes and percent escapes, and
nothing from the group folder is reachable. Everything the browser does with the group goes
through the relay and the iroh connection of the node, as a paired device. No project content,
key or token passes over this port.

The bundle is code the browser runs with the browser's device key in its storage, so a page
altered on the way could read that key. The node warns in its log when `--web-listen` is not a
loopback address. For use beyond one trusted network, serve the bundle over https (a reverse
proxy or a tunnel in front of a loopback port).

## Membership signed by device keys and the recovery key

Status: built in round ten. The places where the code does less than this design are marked "Not built
yet".

Before round ten the device list was signed with the group key, which every device that was ever paired holds,
removed ones included. A removed device could sign a list that adds a new key of its own, and the list reached
the group through a member that has not heard of the removal. Round nine (#131) replaced the group key on each
removal, and the first draft of round ten (`1296e76`) let devices remove each other through a causal log with
witnesses. Reviews broke both, for one reason: a removed device kept something that could change membership,
an old key in #131, a backdated entry in `1296e76`. In this design a device removes no other device. Removal
takes the recovery key, which no device stores.

Groups made by develop are not carried over: there was no public release, and this version asks for a new
group when it finds a `group.state` of the earlier format.

### Threat model

The removed device R, in the hands of an attacker:

- holds its own device key and every secret it ever held: session documents and peer lists it decrypted, and
  the group state;
- runs a changed program: it signs anything with its own key, writes any time and any epoch number into what it
  signs, repeats messages and holds others back;
- makes new device keys whenever it wants;
- reaches a member that was offline at the removal before that member hears of it, and keeps talking to it
  until it does.

Out of scope: a member that is malicious while it is a member, and a device that is compromised at the moment
the recovery code is typed on it (see Lost code and a compromised device).

### Keys

| Key | Who holds it | What it signs |
|-----|--------------|---------------|
| Device key | each device, in `device.key` (the browser in its storage) | `Add` of a new device, the device's own name record, everything a device signs today outside membership (leases, snapshots, peer records, messages) |
| Recovery key | nobody; it is derived from the recovery code when needed and erased after one signature | the member list of each epoch |

The group key goes away. It authorizes nothing in this design, so it is not generated, not sealed into a
grant, not stored in `group.key` and not kept by the browser (`KEY_GROUP_KEY` in `taco-web`). Machine hints
move into the member list and into `Add`.

The recovery code is the first form of the recovery key. It is 12 words of the English BIP-39 list (2048
words, each fixed by its first four letters), taken from the `bip39` crate of rust-bitcoin, which publishes it
under CC0-1.0. The words carry 128 random bits and a 4-bit checksum, the first four bits of SHA-256 of the
random bits, as in BIP-39. The Ed25519 signing key is HKDF-SHA256 with the salt `taco/recovery-key/1` (ASCII),
the 16 random bytes as input key material and the info `ed25519 signing key` (ASCII), 32 bytes long. This is
not the BIP-39 seed: there is no PBKDF2 and no passphrase, and a wallet that reads the same words derives
unrelated keys. A slow derivation is not needed, because 128 random bits cannot be guessed against the public
key. The public key is the group id: the name of `refs/taco/<group>/`, the group in a pairing code, the input of
the machine hint. A later round can keep the recovery key in a passkey or a hardware key (WebAuthn). For that,
the member list has a field of further recovery public keys, empty in this round, through which a list signed
by the code can admit a passkey without a new group.

### The group state

`group.state` holds:

- the member lists of the highest epoch, signed by the recovery key (one, or up to four when the code was used
  on several devices at once). A list holds the group id, the epoch number, each member as its device id, the
  ids of the devices that added it and whether it is a browser, the ids of the removed devices (those removed
  so far that a list named, and those this list removes that no list named), the further recovery keys (empty) and the time it was written (for display). It holds no names and no machine
  hints, so it can lie on the session remote in clear;
- lists of lower epochs that remove a device no other held list removes (at most 16);
- the `Add` entries of the highest epoch, each signed by the device key of a member: the group id, the epoch,
  the new device's id, its name and machine hint as the request gave them, and whether it joined from a
  browser;
- one record per member, signed by that member: its name and its machine hint. The creator signs one with
  the group; every other device's node signs one when it first starts in the group (the name announced at
  start, when the device has no record yet). Until it arrives, the name of the `Add` is shown, and after a new
  epoch, the short id.

The members follow from these in four steps:

1. Removed: every device that an authentic list held removes. It applies to every later epoch, whichever list
   is the newest (Removed devices).
2. Base: the highest epoch e with an authentic list, and the devices in every list of epoch e, less the
   removed ones.
3. Added: an `Add` of epoch e counts when its signature verifies, its author is a member and not a browser,
   and the device it adds is not removed. An author's entries come in when the author becomes such a member.
4. Budget: of the `Add` entries of one author that pass step 3, the 32 with the lowest hashes count, one per
   device. All counting entries of an epoch are at most 1024, and no entry that brings a new device counts
   once the group has 2048 members. Both limits take the entries in order of priority, then of hash (Which
   `Add` entries count). An entry outside the budget is not kept. The budget belongs to the time between two
   uses of the code: a new list starts a new epoch, and every author starts again from zero. The creator of
   the group has its own 32, apart from the devices it added.

#### Which `Add` entries count

The priority of an entry is the depth of its author plus its place among the author's own entries by hash. A
device of the list has depth 0; a device an `Add` brought in has the depth of that entry's author plus one.
So the first entry of a device of the list has priority 1, its second priority 2, and the first entry of a
device it paired priority 2. A device may have any number of adders: no limit on adders drops an entry.

A limit on a shared budget has to drop some entry once more entries arrive than it holds, and whether an
entry counts cannot depend on what arrived first, or two devices would disagree for good. So no rule keeps
every entry that counted before others arrived. This rule makes the entries a thief R can sign reach an honest
entry only by number at lower priorities. Each key of the list has one entry of priority 1, and a key R adds
in the epoch has a depth one higher than its adder's. With B devices in the list, every device of the list has
its first entry counted while B is at most 1024, whatever R signs, and its k-th entry while fewer than 1024
entries of the whole group have a priority below k plus the device's depth. Of R's keys only those in the list
start at depth 0, and each of them is a key the person kept at an earlier use of the code. A device paired in
this epoch by a device of the list has depth 1, and its own first entry has priority 2.

What is left: R's keys in the list can still fill the epoch with entries of higher priority, so that an
honest device stops pairing for this epoch (the pairing ends with `Budget`). Removing R with the code starts a
new epoch without R and without its keys (What a stolen device can do). Before this rule the entries were
taken in rounds, then by hash, and a device kept at most four adders: four keys of R in the list, with hashes
ground below the hash of an honest `Add`, took every place of the device it named and the honest entry was
dropped from every copy.

The lists carry who added each device without a limit per device, at most 8192 adders in a list in all. When
more would be written, the code cuts the longest `added_by` to its first adders, never below four per device,
and the adders of a device are only the members that stay. The list names the adders of a device in an order
no hash decides: devices of the list before devices added since, then those with fewer adders between them
and a root, then the order of the members. A thief's keys are at least one step further from a root than the
thief, so they cannot push an honest adder at the thief's distance or nearer out of the cut by grinding hashes.
What stays: keys of R that a person kept in a list, at the same distance as an honest adder and earlier in the
members, come before it.

All `Add` entries of one device count, one per author, so the record of who added a device does not depend on
which entry arrived first. The state is a function of the lists and entries held: a higher epoch replaces the
base and the `Add` entries of a lower one, a list of any epoch can only add to the removed devices, and
within an epoch more `Add` entries can only add members. Two devices that hold the same lists and entries
compute the same members, whatever the order of arrival. Two devices that hold different entries over the
budget agree once they have exchanged them, because the lowest hashes win on both.

#### Removed devices

A list removes devices in two fields. `removed` holds the removed devices that a list named as members; each
list carries them into the next, at most 4096 over the life of a group. `removed_unlisted` holds the devices
this list removes that no held list names: devices only `Add` entries brought in since the previous list.
Later lists do not carry them, so the keys a thief adds, up to 1024 an epoch and up to 2047 with one removal,
use up nothing of the 4096, and the code removes R with all its keys as often as R comes back.

Such a device does not come back. Its `Add` entries are of an old epoch and count for nothing. A member's new
`Add` for it is refused while the list that removed it is held, and that list is held, among the 16 removal
lists, as long as no other held list removes the device. A list of the same epoch signed on a device that had
not seen the removal names the device as a member; the base is the devices in every list of the epoch, and the
removing list does not name it, so it stays out, and from then on the list that names it makes the next list
the code signs carry it in `removed`. The limit: after 16 newer removal lists the list may be dropped, and then
a member could pair the old key again as a new device. The key is R's, so that is no more than R pairing a new
key, which needs a member to accept the pairing. A device named in a list counts against the 4096 when it is
removed, so R uses that budget only through keys the person kept with the code; each such removal of up to
1024 keys takes two uses of the code.

### Changes of membership

- A group is created with epoch 1. The first device makes the recovery code, derives the key, signs the list
  with itself in it, erases the key and shows the code once.
- Any native member pairs a new device: the introducer signs an `Add` with its device key and sends the state
  in the grant, as now (`Pairing::accept` without a group key). `taco-node` adds a device the same way
  (`GroupDir::enroll` signs an `Add` with the device key in place of `state.add_device(&group_key, ...)`). A
  node that pairs a browser (`PairHub`) marks the `Add` as a browser's.
- A browser does not pair other devices, and an `Add` signed by a browser member does not count. A browser
  member is one that joined through the browser pairing of a node; the list carries the mark into later
  epochs. A device is a browser only when every `Add` of it that counts says so. A thief R that signs a
  second `Add` with the mark for a laptop an honest member paired does not make it a browser, so R cannot stop
  the laptop pairing or void the devices it paired. The other way round, R can sign an `Add` without the mark
  for a browser and let it pair; that gives R nothing, since R adds devices itself. A device whose mark a
  later `Add` clears has its own entries come in then, so the devices it paired count.
- The list the code signs writes the mark of a device added since the previous list from the `Add` entries of
  the authors that stay: the device is a browser when all of them say so. An entry of a device that leaves with
  this removal has no say, so the list that removes R writes a browser R's entry cleared as a browser again,
  and a laptop R marked as a full device. A device of the list keeps the mark the list gives it, since `Add`
  entries for it do not count. While R is kept, its entry is a member's like any other: a list made to remove
  another device writes the mark the group shows, and the device then keeps it. Only the device that paired
  the browser clearing the mark was the other choice; the mark of a device paired twice, by R and by an
  honest member, would then depend on which entry is the first, which R can choose by its hash.
- A device renames itself with its own record, without the code.
- Removing a device takes the code. The device where it is typed derives the key, signs the list of epoch e+1
  and erases the key (the key and the text of the code are overwritten in memory, `zeroize`). The list names
  the members that stay, as that device knows them, with the devices that added each one (carried from the
  previous list, or the authors of the counting `Add` entries), and adds the removed ones to the removed
  devices. A device the list does not name is not a member in epoch e+1, whether it was removed by name or
  not heard of.
- The node notes in `group.seen` when it last heard another member (at most once every ten minutes). The window
  and `taco-node group remove` read it before the code is typed: when it is missing or older than seven days,
  they say when the device last heard from the group and that the list may miss devices paired since; the
  person can sign all the same. A list signed on a device several epochs behind is of a lower epoch than the
  group's: it adds nobody, and the devices it removes are removed all the same (step 1). Not built yet: asking
  the members for the newest state and waiting for it up to ten seconds before signing.
- A machine that pairs again gets an `Add` as a new device. Its old entry stays until it is removed with the
  code; the pairing dialog names the old entry and says that the recovery code removes it.
- "Leave this group" deletes the device's own files, as now. Its entry stays until it is removed with the code.

### Reading a list and an `Add`

- A list is checked against the group id, one Ed25519 verification, and every device takes it from any
  source: the check needs nothing but the public key. A list identical to one held is skipped. A list of a
  lower epoch is checked only when it removes a device that is not removed yet; it is then kept for its
  removed devices (step 1) and changes nothing else.
- A list of a higher epoch replaces the held lists of the highest epoch, and every `Add` of the lower epoch and
  every record of a device that is not a member are dropped.
- Two different lists of the same epoch arise when the code is typed on two devices at once. Both are kept
  (at most four per epoch; only a holder of the code can sign one). The base is the devices in every one of
  them, and the removed devices are those of any of them. Typed at once to remove X on one device and Y on
  another, the code removes both. A device that saw only one of the two and signs epoch e+2 from it would
  name the other removed device again; step 1 keeps it out, because the other list of epoch e+1 still
  removes it.
- An `Add` is dropped before its signature is checked when its epoch is not the current one, when its author
  is not a member (an `Add` by a device that an `Add` in the same message adds is checked after that one),
  when the device it adds is removed, when it is held, or when its name is not the
  name the group would keep (`clean_name`: no control characters, trimmed, at most 64 characters). The budget
  of step 4 is applied after the check, so a forged entry cannot use up an author's budget.
- A group holds at most 2048 members, a list names at most 8192 adders and at most 2048 members and unlisted
  removed devices together, and at most 4096 devices that a list named are removed over the life of a group
  (Removed devices). An `Add` that would bring a member beyond the first limit does not count, the code
  refuses a removal beyond the last, and a list beyond any of them is not taken (the code never signs one).
  With these limits and those of step 4, the largest state a device can hold encodes to about 10.6 MiB, nine tenths of it the 20 lists; the test
  `the_largest_possible_state_fits_the_limit` builds it. The limit on an encoded state is 12 MiB, below the
  16 MiB of a network message, so a device always loads its own `group.state` and every member takes it. A
  group that reaches 4096 removed devices that lists named is created again.
- An encoded state over 12 MiB is refused whole. An `Add` over a budget is dropped and the rest of the state
  is taken.
- One message is read for at most 20 lists, 2048 `Add` entries and 2048 records, which is what a held state
  carries at most; the rest of it is not read. So an attacker who is a member can make a device check at most
  about 4100 signatures per message.
- The `Add` entries of a message are indexed by author once and each is looked at once, when its author
  becomes a member, with its signature checked there; the members are computed once per message. A chain of 1024 `Add`
  entries (R adds K1, K1 adds K2, and so on) costs 1024 signature checks and about 0.2 s more in a debug build.
  Before this, every round computed the members again and every computation scanned every entry once per
  round: about 85 s for the same chain, under the write lock `admits()` waits for.
- The members are computed once per merge that changes the state and kept. `admits()` looks the device up and
  verifies nothing. Develop keeps revocations signed by keys outside the list and verifies them on every
  `admits()`; this design has no revocations.

### Where the state lives and how it travels

The group folder holds `device.key` (secret), `group.state` (public: lists, entries and names, no secret),
`group.lock` and `group.inbox/`. There is no `group.key`.

One process writes a group folder and signs with its device key: the one that holds an exclusive lock on
`group.lock` (`File::try_lock`). A running node takes it at start and holds it while it runs; the operating
system releases it when the process ends, also after a crash. The editor and `taco-node group` take it only
for one change and let it go. A process that cannot take it does not write `group.state` and signs nothing
with the device key. It puts a request into `group.inbox/`, written next to its name and renamed: add this
device with this name (a pairing in the editor), set my name, or take this list (signed with the code, which
the requester may sign itself). The writer reads the inbox every second, at most 32 files per round; the rest
wait for the next round, and a requester refuses to add a request while 32 wait. A file over 12 MiB and 4 KiB
(a request to take in any state a device can hold) is answered with an error unread. The writer carries out
each request with the checks above, saves the state and deletes the file. The member lists of a group of 32
devices take about 2.6 KB a list, those of 1000 devices about 78 KB; the earlier limit of 64 KiB held lists
of about 850 devices. The editor sends a removal to its node over the local connection instead, whose frames
are at most 16 MiB with the lists in hex: up to 8 MiB of lists, which only a group near 2048 members with
20 lists exceeds; such a group removes with `taco-node group remove`. A requester that needs the result, the editor during a pairing, waits until
`group.state` holds it, at most five seconds. A request is not signed, so a file put into the inbox can do
nothing that a process of the person's own account could not do in that folder anyway.

Inside a running node several tasks change the state: a hello, the remote's lists, the inbox, a removal from
the editor, a rename, a browser pairing. Each write of `group.state` takes the live state under one lock and
saves it, and the inbox is applied to the live state itself, under its write lock, inside the same lock. So no
write puts back a state older than one written before it; before this, the inbox changed a copy taken before
a hello and could save it over the list of the next epoch the hello had just brought.

Every save writes `group.state.tmp`, syncs it, renames it over `group.state`, and on Unix syncs the folder.
On Windows a rename onto a file another process holds open fails; the writer tries again ten times, 50 ms
apart, and otherwise keeps the old file and logs the error. The writer saves `group.state` before it answers a
request, so a pairing that asked through the inbox grants the new device from the saved state.

The state travels:

- in the hello between members, whole, as now;
- in the grant of a pairing, to the new device;
- in the ref `refs/taco/<group>/members` on the session remote, in clear: the lists of the highest epoch and
  the lower lists kept for their removed devices, all signed with the code. They hold device ids, the devices
  that added each one and the browser mark, which the relay sees in part already, and no name, machine hint or
  address. Every member that writes the peer list writes this ref as well. A reader merges what it reads like
  a hello: it keeps the highest list it has ever seen and every removed device. The git host, or anyone who
  once had write access to the remote, can delete the ref or put back an older one, which delays a removal
  for a member that relies on the remote; forging a list needs the code;
- to the browser in the grant and the hello of its node, kept in its storage (`KEY_GROUP_STATE`).

The peer list blob carries the epoch of its writer's list inside the encryption. A reader takes no records
from a blob whose epoch is lower than its own. A blob from before a removal was encrypted to the removed device
as well, and its records were checked against an older list; the git host or a former holder of write access
can put such a blob back, and members past the removal do not take it. Records of devices outside the reader's
members are dropped in any blob, as before.

The epoch of a blob is not authenticated. age encryption does not say who encrypted, and the epoch is not part
of any signed record, so anyone who can write the ref (the git host, a former holder of write access) can
encrypt a blob to the members, whose keys follow from the public device ids, with any epoch. A blob with a high epoch passes the epoch check. The protection is the
member filter: the reader keeps only records signed by devices its own list admits, each record signed with
the device key inside the encryption. A removed device's records are dropped whatever epoch the blob names.
What a forged epoch can do is bring back older records of current members (stale addresses), which the next
publish of each node replaces.

Every node, and the browser, applies a list as soon as it has merged it in memory, before it saves it. From
then on it refuses a device outside the members on a new connection and on each request of an open one,
closes the connections it holds with such a device (code 403, `removed from the group`), sends it nothing,
encrypts the peer list and session documents to the members only, and stops serving browser pairing when it is
itself not a member (from #131, `1f56d93`, with membership in place of the group key).

### What a stolen device can do before the code is typed

R is a member until the list of the next epoch reaches a device. Until then it does what any member does: it
reads session documents, runs tasks and agents, and signs `Add` entries for keys it makes itself. It needs no
other member for that, and its `Add` entries reach every member through the hello, online ones included. Those
keys are members of the epoch.

The list of the next epoch names the members, so it ends all of that. R and every key R added are out unless
the list names them. A key R adds after the list was signed is of the old epoch and counts for nothing.

Keys R added can also pass into a list unnoticed: the code is used to remove some other device D while R is
not yet known to be stolen, and the window keeps every member it does not tick, R's keys among them. They are
then devices of the list, and a later removal of R has to find them. For that the list records, for each
member, the devices that added it, and the record passes from list to list. Every window that uses the code
ticks, for removal, the descendants of the device being removed through all epochs: every member that no
chain of adders links to a root outside the devices being removed. A root is a member none of whose adders is
a member: the first device, a device the code put in, a device whose adders were removed earlier. Keys of R
that add only one another, in a chain or in a cycle (K1 adds K2 and K2 adds K1), reach no root and are
ticked. A device that some other device added as well is not ticked, and the window shows both who added it.
The device where the code is typed counts as a root for this: it does not remove itself, so it is not ticked,
and neither is any device it links to, even when the device being removed added it. Every such window also marks the devices added since the
previous list, whichever device is being removed, so that a person who uses the code for D sees R's new keys
there.

The limit of this: the record says which device signed an `Add`, not who stood at the device. Keys R added
through a member's honest pairing (that needs a code shown on the member, so the person's hand) count as that
member's. A person who unticks a descendant keeps it in. A key that two devices added, R and an honest one,
stays until it is removed by name.

What remains: a member that has not received the list admits R and R's keys until it does, through the hello
of any member, the ref on the remote or a pairing. R can rename itself to the name of another device, so the
dialog shows the short id, the devices that added it and the last contact next to each name.

### Races

- An honest member pairs a device in epoch e while the list of e+1, signed elsewhere, is on its way. The new
  device is not in that list and is out once the member has it. The `Add` is not carried into the new epoch by
  itself, because a carried `Add` could bring back the very device a removal meant to drop. Not built yet: the
  member saying so ("{name} was paired after the group was changed with the recovery code on another device,
  and is not in the group; pair it again"); today the new device drops out of the panel without a word.
- Two lists of one epoch: the intersection, and the removed devices of both for every later epoch.
- A list of epoch e+1 and an `Add` of epoch e arrive in any order: the result is the list of e+1 either way.
- A list signed on a device two epochs behind: it removes what it names, and the members stay those of the
  newest list.

### Lost code and a compromised device

Without the code the group keeps working: devices pair, rename themselves, and are admitted as before. No device
can be removed. When a device is lost and the code is too, the way out is a new group: one device creates it
(with a new code) and the others leave the old group and pair into the new one. The code cannot be changed in
place, because its public key is the group id; a new code is a new group.

Whoever holds the code controls the group: a list signed with it can name any key as a member. A code typed on
a device that is compromised at that moment, by a changed program or by malware, gives the attacker the
recovery key for good. Taco cannot detect that, and the design does not protect against it. The remedy is a
new group. For that reason the dialog asks for the code on a device the person trusts, and the code is not
typed into a browser on someone else's computer.

### Interface

Creating a group shows the code once, in a window of its own: in the editor, "Pair a device" on a device in no
group opens "Recovery code of the new group" first; in the tray, "Create a group on this device" opens the same
kind of window (`taco-tray code-window`). The window shows the 12 words numbered in three rows of four, says
that the code removes devices and that Taco does not keep it, and asks for it to be written down. The group is
created from the code shown only when the person confirms; closing the window or "Cancel" creates no group,
and the code is gone with it. In the editor "Create the group" needs the tick "I have written the 12 words
down" and two of the words, chosen at random, typed back; the tray asks for the confirmation only. There is no
copy button: a clipboard history keeps what it gets.

The words are drawn as text without an accessibility node. The group that holds them is named "Recovery code,
12 words" and says that "Read the words aloud" puts them into the tree. That button gives the group the words
as its value ("1 abandon, 2 ability, ...") until the window closes or the button is pressed again. The
compromise: with the words in the tree, every client of UI Automation on Windows and every accessibility
service on Android can read them, not only the screen reader the person chose. Without them, a person who
cannot see the screen gets no code. The window keeps them out until the person asks and says why.

`taco-node` writes the code only to a terminal. When its standard output is not a terminal it refuses to
create the group, unless `--recovery-code-file PATH` names a new file; the code is then written there with
mode 0600 and the command asks for the file to be deleted once the code is written down. The file is made
(new, not through a link) before the group: when it cannot be made, no group is created whose code nobody
saw. On Windows the option is refused, because a new file takes the access list of its folder and this build
sets no owner-only list; there the code goes to a terminal only. The code never goes into a log.

"Remove {name} from group..." in the Group panel opens a window with:

- the devices that leave: the selected one, ticked, and its descendants through all epochs, ticked (they can
  be unticked), each with its short id, the devices that added it and its last contact;
- the devices added since the previous list, in a marked box, unticked, so that they can be removed in the
  same step;
- the warning of a device that has not heard the group for a week (see Changes of membership);
- a field "Recovery code", drawn as dots with a "Show the words" switch. The words are checked while they are
  typed: the number of words recognized, a word that is not on the list, a wrong checksum, and a code of another
  group ("This is not the recovery code of this group"). Not built yet: asking the Android keyboard for no
  suggestions and no learning.

The field is a widget of its own, not the editor's text field: its text lives in a buffer of 256 bytes
allocated when the window opens (`Zeroizing`), it keeps no undo history, and it never grows, so no copy of the
code is left behind in freed memory. Copy and cut do nothing in it. Its value is never in the accessibility
tree, also after "Show the words": the tree has the name "Recovery code", the role of a password field and the
number of words recognized. "Remove N devices" is enabled when the code checks out. The words are checked on
the UI thread as they are typed, which derives the key once to compare it with the group id (well under a
millisecond); the key that signs is derived, used and erased on a thread of its own. The buffer is erased when
the removal starts and when the window closes, so after a failure the code is typed again. The list goes to
the node, which saves it and spreads it. The status bar then names the removed devices and says that the
others refuse them once the list reaches them. Each error is a label, each device is a check box named after
the device, and the whole window works from the keyboard. Copies the operating system makes (an input method,
a keyboard that learns) are outside Taco's reach.

Copies of the words in memory. Reading a typed code (`RecoveryCode::parse`, `check_partial`) compares each
word with the list byte by byte, with ASCII letters folded, and allocates nothing (test `code_copies` of
taco-identity counts the allocations); a letter outside ASCII matches no word. `taco-node init` lays the
words out in one buffer of fixed size that is overwritten when dropped (test `code_copies` of taco-node). The
field, after "Show the words", and the window of a new code draw the words from the buffer one character to a
run of text (`taco_ui::letters`). What is left, and why:

- The kit copies the text of each run into the frame and keeps shaped text in a cache keyed by a copy of
  it, without overwriting either. With one character to a run they hold single letters without their order,
  not words. The letters themselves stay in that memory.
- The masked field draws one dot per letter; the count of letters per word is on the screen anyway.
- "Read the words aloud" puts the words into the accessibility tree as a string, by the person's choice, and
  the screen reader gets its own copy. The tree is rebuilt each frame, so the copies are freed unwiped.
- `taco-node init` printing to a terminal goes through the buffer of standard output, which the process
  reuses and does not wipe; the terminal keeps the lines in its scrollback. The code file is written
  unbuffered.
- `taco-node group remove` reads standard input, the hidden line and `--recovery-code-stdin` alike, through a
  duplicate of descriptor 0 (on Windows of the standard input handle, `DuplicateHandle` through the standard
  library) into its own buffer, overwritten when dropped. `io::stdin()` would read through a buffer of 8 KiB
  that lives as long as the process and is never wiped; it is not used. A line is read a byte at a time so
  nothing after it is taken. The terminal driver and the pipe keep their own copies in the kernel. The
  test runs on Unix only; the Windows path (`GetStdHandle`, then a duplicate of the handle) is short and
  was not compiled on the machine where it was written.
- The text the person types reaches the editor as events of the windowing system (`TextInput::Insert`),
  copies the toolkit and the input method make before the field sees them.

The browser does not take the code: it shows no "Remove ... from group..." button, and devices are removed in
the app and with `taco-node` only.

`taco-node group remove NAME|ID --group-dir DIR` prints the devices that leave (`--only` keeps the
descendants), the devices added since the last list and the warning of a device that is behind, asks for
`yes` (`--yes` skips it), and reads the code from the terminal without echo, or all of standard input up to
4 KiB with `--recovery-code-stdin` (scripts and tests), so `< code.txt` with the file of `init` works. Without
a terminal and without that switch it refuses. `--recovery-code-stdin` needs `--yes`: otherwise the question
would read its answer from the same input, the first line of the code, into a plain string. Every reader of the code (this command, the window, the tray's
check) leaves out marks of numbering, a number with a dot ("1.", "12."), when the mark is the number of the
word after it, so a code copied with its numbers is read. A mark out of order is an error that names the
word ("the number before word 3 is not 3"); a number without a dot is a word that is not on the list.
The device it runs on is never among the devices that leave, as in the window: when it is a descendant of
the named device, the command says that it stays and that a device leaves the group itself (or is removed with
the code on another device). `taco-node group list` prints the removed devices after the members under "Removed with the recovery code:",
each with the date of the list that removed it (from #131, `c7167fc`).

### The attacks of the three reviews

Two reviews of #131 and the review of the first draft of this round (`1296e76`):

| Attack | In this design |
|--------|----------------|
| develop: a removed device signs a list with the group key that adds a key of its own, through a member that was offline at the removal | No group key exists. Only the recovery key signs a list, and no device holds it. Before the code is typed R adds keys with `Add` entries of the current epoch. The next list leaves them out when the window ticks them, which it does for R's descendants; a list made to remove another device keeps them unless the person ticks them (see What a stolen device can do). |
| #131, first review: a device forks the chain at an earlier epoch with that epoch's key, removes that epoch's signer and wins through an offline member | Every epoch's list is signed by the same recovery key, which R never held. A list of a lower epoch is dropped unread. A device removes nobody. |
| #131, first review: after a replacement, or as the target of the losing remover of two concurrent removals, a revoked device backdates a revocation of its revoker and signs a list under the current key | There are no revocations and no times that count. A replacement is an `Add`; the old entry goes only through a list signed with the code. |
| #131, first review: `docs/security.md` promises more than the code does | This section names what stays: a stolen device is a member until the code is typed, a member without the list admits it until the list arrives, a lost code leaves every device in, and a code typed on a compromised device gives the group away. Each claim has a test. |
| #131, first review: `HubKeys::current` falls back to the old key on a removed device | The hub holds no group key. It signs an `Add` with the device key and offers no code while the device is not a member. |
| #131, second review: a removed device signs a list of an older epoch that adds a key, and that key signs a competing rotation | Nothing rotates, and an older epoch is dropped unread. An `Add` of an older epoch counts for nothing. |
| #131, second review: a superseded record signed by such a key removes any member for good and breaks every later `rotate()` | No record of a device removes anyone. The list of removed devices is part of a list signed with the code. |
| #131, second review: a device out but holding the current key plants a key through a list of a higher version before the follow-up | A higher epoch needs the recovery key. A device out of the current list is not a member, so its `Add` is dropped before the signature is checked. |
| #131, second review (develop): revocations signed by keys outside the list are kept and verified on every `admits()` | No revocations. An `Add` of a non-member is dropped before verification; `admits()` verifies nothing. |
| `1296e76`: a backdated counter-removal wins through an offline member | A device removes no device, so there is no counter-removal. |
| `1296e76`: a fork of an author's chain voids the `Add` entries it signed earlier | There are no chains. An `Add` stands for its epoch, whatever else its author signs. |
| `1296e76`: the `Import` signed by a holder of the group key is a way in | No migration and no `Import`; groups from develop are created again. |
| `1296e76`: old revocations come back to life | There are no revocations. A removal is in a list signed with the code, and the removed devices of every list of every epoch stay removed (step 1), also when a newer list leaves one out. |
| `1296e76`: an offline member is flooded until a limit splits the group for good | The budget is per author and applied after the signature check, so a flooding device uses up its own 32 and, through the keys it adds, part of the 1024 of the epoch. Which entries count is fixed by their priority and their hashes, so two members that exchanged their entries agree. Until the next list, honest entries of a higher priority than the flood can fall outside the 1024; the first entry of each device of the list always counts (Which `Add` entries count), and the list starts a new epoch. |
| `1296e76`: the result depends on the order of arrival | The members are a function of the held lists and entries (The group state). Nodes that hold different entries differ until a hello brings them together, as before. |
| `1296e76`: two writers sign with one device key | One writer per folder, by a lock; other processes send unsigned requests through `group.inbox/`; atomic saves. |
| `1296e76`: the costs as described were not the costs of the rules | The costs here are those of the rules above: one verification per list that adds something, one per `Add` that passed the checks before it, one per newer record of a member, within one message. The tests count them on a hostile state of the maximum size. |
| `7d04beb`: keys R added before the first use of the code pass into the list and a later removal of R does not tick them | The list records who added each member, through epochs, and the window ticks R's descendants; the limit is described under What a stolen device can do. |
| `7d04beb`: a removal is lost when a newer list leaves it out (two lists of one epoch, a code typed on a device that is behind) | The removed set is the union over every authentic list of any epoch. |
| `7d04beb`: the remote channel promised more than it gives | The ref on the remote can be withheld or rolled back by the git host, not forged. The text says so. |

The security review of the built code (PR 132), attacks by a stolen member device R:

| Attack | In this design |
|--------|----------------|
| `Add` entries with names of about 480 KiB, two messages each under the old limit of 512 KiB, make `group.state` too large to load; the removal window, `taco-node group remove` and a restarted node fail, so R blocks its own removal | An `Add` whose name is not the name the group keeps is dropped. The limits on members, adders and removed devices bound the largest state below the limit of 12 MiB (Reading a list and an `Add`). Tests: `adds_with_long_names_are_dropped_and_the_state_still_loads`, `a_full_epoch_of_the_longest_entries_still_loads_and_is_removed`, `the_largest_possible_state_fits_the_limit`. |
| R's keys add one another in a cycle (K1 adds K2, K2 adds K1), so each has an adder that is not ticked; the old rule ticked a device only when every adder was ticked, so the cycle passed into later lists and a removal of R left it | A device is ticked when no chain of adders links it to a root outside the targets; the editor and `taco-node group remove` both use it. Tests: `keys_that_add_each_other_in_a_cycle_are_ticked_with_the_thief`, `a_member_whose_adders_are_gone_is_not_ticked`. |
| Any counting `Add` with `browser: true` marked a device as a browser for good, so R could stop an honest laptop pairing and void the devices it paired | A device is a browser only when every counting `Add` says so (Adding a device). The first adder's mark alone was the other choice; R can be first by an earlier round or a lower hash, so it was not taken. Test: `an_add_by_the_thief_does_not_make_a_laptop_a_browser`. |
| A chain of 1024 `Add` entries costs about N³ on every merge and load, under the write lock `admits()` needs | The entries are indexed by author and the members computed once per message; an entry's signature is checked when its author becomes a member. Measured in a debug build on the development machine: merge 88.5 s and load 90.7 s before, 6.6 s and 6.6 s after, of which 6.4 s are the 1024 signature checks of dependencies built without optimisation. A message is read for at most 20 lists, 2048 `Add` entries and 2048 records. Test: `a_chain_of_adds_as_long_as_the_epoch_allows_costs_each_entry_no_more_than_a_short_one`, which counts signature checks and reads of entries and not seconds. |
| The node's inbox changed a copy of the state taken before a hello and saved it, over the list of the next epoch the hello had saved meanwhile | Every write of `group.state` in the node goes through one writer that saves the live state under a lock, and the inbox is applied to the live state under its write lock (Where the state lives). Test: `the_inbox_and_a_hello_both_end_in_the_file` (taco-node), which lines the two writers up on the lock. |
| `taco-node init` made the group before the code file, so a file that could not be made left a group whose code nobody saw; on Windows the file had the folder's access list | The file is made first, with `create_new` and mode 0600; on Windows the option is refused (the code goes to a terminal). Test: `a_code_file_that_cannot_be_made_creates_no_group`. |
| Copies of the code in memory: a lower-case copy of each typed word, the shown words copied into a string and the frame each frame, the words of `taco-node init` formatted into temporaries | Words are compared without a copy; the shown words are drawn a character to a run; `init` writes into one fixed buffer. What stays is listed under Copies of the words in memory. Tests: `reading_a_typed_code_copies_no_word`, `letters_outside_ascii_are_no_word`, `the_code_is_laid_out_in_one_buffer`. |
| The epoch of a peer blob is not authenticated (age does not prove the author) | Described under The peer list: the protection is the filter on members' signed records. |
| The inbox design said requests beyond 32 are deleted; the code leaves them for the next round | The design now says what the code does, which the test `the_inbox_is_limited_in_count_and_size` already checked: deleting would drop requests of the person's own processes in a burst. |
| 64 KiB per inbox request: do the lists of 32 and more devices fit | 32 devices take about 2.6 KB a list; the limit is now 12 MiB and 4 KiB, a `Merge` of any state a device can hold. Test: `the_lists_of_a_large_group_fit_the_inbox` (1000 members, about 78 KB). |
| From the acceptance tests: the file of `taco-node init` is numbered (" 1. word") in three lines, the reader of the code took "1." for a word, and `--recovery-code-stdin` read one line, so the file could not remove a device | Marks of numbering are left out when they carry the number of the next word; a mark out of order is `CodeError::Numbering`; standard input is read whole up to 4 KiB. Tests: `a_numbered_code_gives_the_same_key`, `a_mark_out_of_order_or_a_bare_number_is_refused`, `a_mark_being_typed_is_no_problem_yet`, `the_code_on_standard_input_is_read_whole_up_to_4_kib`, `the_file_of_init_on_standard_input_removes_a_device`. |

The second security review of PR 132:

| Attack | In this design |
|--------|----------------|
| R and three of its keys are devices of the list. M pairs a phone H; R signs `Add(H, browser)` from all four keys with hashes ground below M's entry. The limit of four adders a device dropped M's entry from every copy, so H was a browser added only by R's keys and left with R. The same entries could take the last places of the epoch or of the 2048 members | No limit on adders per device; the epoch and member limits take entries by priority, so the first entry of every device of the list counts whatever others sign (Which `Add` entries count). Tests: `keys_of_the_thief_do_not_push_out_the_add_of_an_honest_member`, `a_flood_of_the_thief_does_not_use_up_the_epoch_for_an_honest_member`, `a_list_cuts_the_longest_adders_first`. |
| Not an attack: the old laptop X added this desk D and D added a phone P. Removing X on D left D out of the targets, but P stayed ticked as "added only by a device that leaves" and went into the removed devices for good | The removal plan of `taco-node` and the window of the editor count the descendants with this device as a root that stays (`GroupState::descendants_keeping`), so what it paired stays too. Tests: `a_removal_plan_leaves_the_devices_this_one_paired` (taco-node), `the_remove_dialog_keeps_the_devices_this_one_paired` (taco-app). |
| One `Add` without the browser mark from any full member, R included, made a browser a full device, and the next use of the code wrote that into the list | The list takes the marks of the authors that stay only (Changes of membership). Within the epoch the mark is still the AND of every counting entry, as point 3 needs; what R gains there is a browser that pairs, which R can do itself. Test: `the_thief_cannot_make_a_browser_a_full_device_in_the_list`. |
| The 4096 removed devices were a budget for the life of the group, and every list carried all of them. R fills an epoch with 1024 keys (32 keys of 32), up to 2048 members; removing R with them added up to 2047 ids. After two or three such incidents the code refused ("create it again"), and removing R alone left its keys as full members | Devices only `Add` entries brought in go into `removed_unlisted` of the list that removes them, which later lists do not carry (Removed devices). Test: `removing_a_thief_with_its_keys_again_and_again_does_not_use_up_the_removals`: five incidents, over 4096 devices, every removal goes through, and the keys of the first stay out after their old entries are replayed, a member tries to add one, and two lists signed meanwhile on a device that had not seen the removal name them as members. |

The third security review of PR 132:

| Finding | In this design |
|---------|----------------|
| The cut to 8192 adders kept the first adders in the order of priority and hash, which R sets by grinding: an honest adder could be cut and the device then left with R | The list orders the adders of a device by whether they are devices of the list, their distance from a root and their place among the members (Which `Add` entries count). Test: `cutting_the_adders_keeps_the_honest_one_whatever_the_hashes`. |
| Without `--yes` the question "Type yes" read the first line of the piped code into a plain `String` | `--recovery-code-stdin` without `--yes` is refused before anything is read. Test: `the_code_on_standard_input_needs_yes`. |
| The code read through `io::stdin()` left a copy in the 8 KiB buffer of standard input, which nothing overwrites | Standard input is read through a duplicate of descriptor 0, with no buffer of the standard library (Copies of the words in memory). Test: `standard_input_is_read_without_the_buffer_of_the_standard_library`, which puts a pipe on descriptor 0 and counts allocations of 8 KiB. |

### Tests

Each attack of #131 and of develop gets a test that runs it against develop's `GroupState`, where it succeeds,
and against the new state, where it fails. The rotation of #131 does not exist in develop, so those tests run
the develop form of the step: a list signed with the group key, a backdated revocation. The attacks on
`1296e76` were on a design that was never built; their tests run the same step against the new rules. Further
tests: keys R added in epoch 1 that pass into the list of epoch 2 and are ticked when R is removed in epoch 3; a
list signed on a device two epochs behind; two lists of one epoch and the next list built from one of them; R
using up the budget of epoch 1; an `Add` of one device by R and by an honest member; a hostile `members` ref and
a rolled-back peer blob on the remote; the same lists and entries merged in every order give one result; a
member offline at the removal, reached by the removed device first and then by the list; an `Add` of the old
epoch after the list; an `Add` signed by a browser; one writer with `taco-node group remove` and the editor
beside a node; the code checked word by word, and `taco-node` refusing to print it outside a terminal.

## Not covered

- Traffic metadata: device ids at the relay, packet sizes and timing, and the size and the times of
  the peer list blob on the git host (its content is encrypted).
- The content of snapshots on the session remote (see above).
- A device key in other hands: whoever holds a member's key is a member until a list signed with the
  recovery code leaves it out. Whoever holds the recovery code controls the group.
- The metadata in `refs/taco/<group>/members` on the session remote: device ids, which device added which,
  and the browser mark, in clear.
- Public relays are run by a third party. A company that processes client code uses its own
  relay (spec section 10, `relay.md`); it changes who sees metadata, not whether content is encrypted.
