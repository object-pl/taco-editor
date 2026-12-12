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
| Pairing in the editor and the tray through a relay (`taco-pair` `pair` and `net`, iroh, `taco/pair-sealed/1`); the default | QUIC with TLS 1.3 to an endpoint the introducer starts for this one code, and inside it the same sealed frames as on the local network. The group key inside the grant is also encrypted to the new device's key (age). | The joining device dials the endpoint key the code names (`node=`), so another endpoint fails the handshake. The frames are checked as on the local network. |
| Pairing in the editor and the tray on the local network (`taco-pair` `pair`, TCP), next to the relay | Every frame is sealed with XChaCha20-Poly1305 under keys derived from the token in the code (`taco_identity::pairchannel`). The group key inside the grant is also encrypted to the new device's key (age). | A frame not sealed with the code's key gets no answer and does not use up the code. The joiner accepts only an answer sealed with the same key. |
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
  code can read the request (device name, device id) and the signed group state. The group
  key stays protected by the second layer, because the grant seals it to the joining device's
  own key.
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
again to the devices of the signed list as it is now, and updates the ref conditionally; a node
revoked later cannot read what was written after its revocation.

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

A device is removed from another device of the group: "Remove from group..." in the Group panel (select
the device's row first; the palette command is "Group: Remove the selected device from the group") or
`taco-node group remove NAME|ID --group-dir DIR` (`taco-node group list` prints the names and ids). Both
ask first and name the device. The device that removes signs a revocation of the other key with its own
key (`GroupState::remove_device`) and saves it to `group.state`; a node running on that folder takes a
file written by `taco-node group remove` over within a second. A device does not remove itself: it
leaves ("Leave this group"), which deletes its own membership files and tells nobody.

The revocation travels like every change of the device list: in the hello the nodes exchange, merged by
each node that hears it and saved to its `group.state`. After a removal the node gossips at the active
pace for 30 seconds, so the other devices that are online have it within seconds. A device that is
offline takes it over when it next talks to a device that has it. From the moment a node has the
revocation:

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
removes a device on one of three nodes and checks that the third node saves the revocation, that both nodes
refuse the removed key, and that the same machine pairs again.

What the removed device still has:

- Everything it received before the removal: the files and snapshots it fetched, the session documents and
  peer lists it decrypted, and the group key. Every paired device holds the group key (the grant seals it to
  the new device). Taco cannot take any of this back.
- Access to the session remote, if its git credentials work there: the remote is a git server with its own
  accounts, and the snapshots on it are plain git objects (see Session remote). Change the token of the
  remote when the device is lost.
- A device that has not heard of the removal yet (offline at the time) still admits it, until it talks to a
  device that has the revocation.

The group key is the open end. The device list is signed with the group key and a merge takes the list
with the higher version, so a removed device can sign a list that adds a new key of its own. Every node
refuses it on the connection, so the list has to reach the group through a member. The way in is a member
that is offline when the removal is made and that the removed device reaches first: that member takes the
new list, admits the new key, and passes both on to the others. The revocation of the old key stays in
force; the new key is a new device. For the routine case (a tablet removed and paired again by its owner)
this is no risk. For a lost or stolen device it is, and the remedy is a new group key: a new group created
on one device, and the others paired into it. Rotating the key of a group in place (a new key, the list
signed again, the key sealed to each remaining device, the refs of the group moved to the new group id)
is not built yet.

A removed machine comes back only with a new key. "Join a group" on it, after "Leave this group", is
refused under the old key (`device is revoked`) and asks once more under a new key with the same code: a
refused request leaves the code usable. The introducer adds it as a new device, or replaces the entry of
the same machine when the person says so.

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

## Membership signed by device keys

Status: the design of round ten. The code follows it in later commits; until it lands, "Removing a device"
above describes what runs.

In develop the device list is a document signed with the group key, and every device that was ever paired
holds that key, removed ones included. A removed device can sign a list that adds a new key of its own, and the
list reaches the group through a member that has not heard of the removal. Round nine (#131, closed without
merging) replaced the group key on every removal. Two reviews still found a way round it each time, because
every earlier epoch left a key that could sign membership. The cause is a secret that every past member
shares. In this design no shared secret signs membership. Every change is an entry signed by the device key of
a member, and a removal voids what the removed device signed outside the state the removal rests on.

### Threat model

The removed device R:

- holds its own device key and every secret it ever held: the group key, the keys of any earlier epoch, the
  session documents and peer lists it decrypted;
- may run a changed program: it signs any entry, picks as parents any entries it knows, writes any time into
  any field, repeats entries and holds others back;
- may reach a member that was offline at the removal before that member hears of it, and keep talking to it
  until it does;
- may be one of several removed devices in one hand (a laptop and a tablet stolen together).

Out of scope, as before: a member's key in someone else's hands while the device is still a member (whoever
holds a member's key is a member), and a member that is malicious itself.

### The membership log

Membership is a set of entries. An entry names the group, the hashes of its parent entries and one action, and
is signed by the device key of its author. Its hash is SHA-256 over a context string and the signed bytes. The
parents are the heads of the log at the author when it wrote the entry, so the entries form a causal graph, as
the changes of a session document do. Entry x is before entry y when x is in the past of y (reachable through
parents); two entries are concurrent when neither is before the other. A device's entries form a chain: each
one has the author's previous entry in its past.

| Action | Written by | Effect |
|--------|------------|--------|
| `Create` | the first device of a new group | Root of the log: the first device, its name and machine hint. Signed also by a key pair made for this one entry, whose public key is the group id; the secret is not stored, so no second `Create` can name the group. In a log that holds an `Import`, a `Create` counts for nothing: in a group from develop every member holds the secret of the group id. |
| `Import` | a device of a group from develop | Root of the log: the legacy state its author held (see Migration). |
| `Add` | the introducer, at pairing | A new device id, its name and machine hint. |
| `Remove` | the device that removes | A device id. The target is out for good: an `Add` of a removed key has no effect. |
| `Replace` | the introducer, when a machine pairs again | A `Remove` of the old id and an `Add` of the new one, which takes the old name and the machine hint. |
| `Rename` | the device itself | Its new name. A device renames only itself. |
| `Seen` | every member | No change of membership. A device writes one after it merged entries that change membership, with its heads as parents. The rules below read from it what each device knew when it learnt of a removal. |
| `Checkpoint` | any member | The state at its parents (see Size and cost). |

No time written by an author decides anything. Entries keep a time for display only (the panel, `taco-node
group list`). Machine records and names, signed in develop with the group key and by the device itself, move
into `Add`, `Replace`, `Create` and `Rename`.

### Which entries count

The rules compute the state from the set of entries alone. Two devices that hold the same entries compute the
same members, in any order of arrival.

1. Authority. An entry counts only if its author is a member in the state of the entry's past: a `Create`,
   `Import`, `Add` or `Replace` that counts and lies in that past added the author, and no removal that counts
   lies in that past.
2. A removal voids its target's entries. When A removes R in entry r, every entry R signed outside the past of
   r is void: entries concurrent with r and entries after it, whatever time they carry. What rests on a void
   entry falls with it: a device added only by a void entry was never a member, so its own entries have no
   authority, and so on down.
3. A device's chain does not fork. A device that signed two concurrent entries forked its own chain, and its
   entries from the fork on are void. An honest device never forks, because its next entry always has its
   last one in its past. The rule stops a removed device from choosing parents older than its own last entry,
   that is, older than its last `Seen`: R cannot claim it never saw what it acknowledged.
4. Counter-removals. A counter-removal of r (A removes R) is a removal of A signed by R, or by a device whose
   authority rests on an entry of R that r voids, and concurrent with r. By rule 2, r voids it and it voids r.
   Rule 5 decides between them.
5. Witnesses decide a counter-removal. The witnesses of a removal r are the devices that are members in the
   state of r's past, other than its author and its target, and other than devices removed later. The removal
   is settled when every witness has an entry with r in its past. The first such entry of each witness, its
   past, and r with its own past make up settled(r). The removal r beats a concurrent removal y when r is
   settled and y is outside settled(r): no witness had y when it learnt of r. Between a removal r and a
   counter-removal y:
   - r beats y and y does not beat r: y is void and r stands;
   - in every other case both stand. A and R are both out, and each removal voids the concurrent entries of
     the other's author, as rule 2 says.
6. Every other conflict of concurrent removals is resolved by the smallest consistent labelling of the
   entries (the grounded labelling of an argument graph). Where it decides nothing, as in a circle of
   concurrent removals (A removes B, B removes C, C removes A), each removal in the circle stands and every
   device in it is out. Entries that are not removals count only when the labelling says they count.

#### Two removals at once, and what a removed device can still do

R signs a removal of A, the device that removed it, with parents from before r. The two entries look exactly
like an honest mutual removal of two devices that were out of touch. No rule that reads only the graph tells
them apart. If one removal won by something the authors control (a hash, a time, the age of a key), R would
win half of the time. If both removals stood but voided nothing, R's other entries concurrent with r, an `Add`
of a new key of its own among them, would stand as well. So the graph alone gives "both stand and both void".
The other members give the asymmetry: they write `Seen` entries, and a backdated counter-removal arrives after
they have learnt of r.

- With at least one witness online: the witnesses hear of r first and write a `Seen`. A counter-removal that
  comes later is outside settled(r). It does not settle itself, because no witness takes an entry of R once R
  is out. So r beats it, and it is void. R keeps nothing and takes out nobody.
- Through a member M that was offline at the removal: R reaches M first, M takes the counter-removal while R is
  still a member in its view, and writes a `Seen` over it. When M later learns of r, its first entry with r in
  the past holds the counter-removal, so neither removal beats the other and both stand. A is out, together
  with A's entries concurrent with the counter-removal. By rule 3 those are the entries A wrote after R's last
  `Seen`: the removal of R and any device A paired since. Those devices and A pair again from another member.
  R stays out, and anything R added is void.
- In a group of two, a removal has no witnesses. A removal and a counter-removal each beat the other, so both
  stand. The thief of the only other device can take A out with it, and A starts a new group (Leave this
  group, then create one). The removal dialog in a group of two says so.
- Two honest members that remove each other while out of touch: with witnesses, the removal the witnesses
  learnt of first wins. When the witnesses disagree, or there are none, both devices are out, and each of
  them pairs again from a device that is still in.

What R cannot do in any case: remove a device other than one that removed it (such a removal is not a
counter-removal and rule 2 voids it), add a device, or keep itself in. The single exception is a circle of
concurrent removals under rule 6: a device that removed A while A was removing R is out together with both.

Until M hears of r, M admits R and whatever R added, as an offline member admits a removed device today.

### What the group key is for after the change

| Use in develop | After the change |
|----------------|------------------|
| Signs the device list | Nothing. An `Import` carries the last list signed with it, once. |
| Signs machine records | Nothing: the hint is part of `Add`, `Replace` and `Create`, signed by the introducer. |
| Group id (its public key) | Stays the id: `refs/taco/<group>/`, the pairing code, the machine hint. A new group still makes a key pair for its id, signs its `Create` with it once and keeps no secret. A hash of the `Create` would bind the id to the root as well, but the `Create` carries a machine hint, which is derived from the id. |
| Pairing checks `group_key.id()` against the code | The check uses the group id of the log. |
| The grant seals it to the new device | Only during the transition version below, for an older joining device whose `JoinGrant::open` needs it and for the legacy list. After that the grant carries no group key and nodes delete `group.key`. |
| Browser pairing on the node (`PairHub` in `taco-node` `web.rs`) | Signs with the device key; the node offers no code while it is not a member (from #131, `1f56d93`, with membership in place of the key). |

### Migration of groups from develop

A device of the new version that holds a develop state and no log writes an `Import` the first time it starts:
the signed list, the revocations, the names and the machine records it holds, verified as develop verifies
them, signed with its device key. The `Import` counts as a set of entries at the root of the log: an `Add` by
its author of every device of the list, and a `Remove` for every revocation, signed by that revocation's own
signer. A revocation is thus a removal by its signer at the root, concurrent with everything, and rules 2 to 6
apply to it with no regard to its time. A legacy revocation by R of A, backdated in develop, now leaves both out
when A also revoked R, where in develop it left R in.

Two nodes that import at once write two roots. Both count: the members are the union of their lists, the
revocations of both apply, and an `Import` whose author is out under the rules adds nobody. A node that
imports late, after another root reached it, adds nothing new, because its list is a subset of the union. A
removed device that writes its own `Import` later, with a forged list or a forged revocation, signs an entry
concurrent with its own removal: rule 2 voids its list, and a forged revocation of its remover is a
counter-removal, which the witnesses settled long before.

What migration cannot repair: a list forged with the group key that reached a node before the node imported.
Its new key is in that node's list and enters the union, as it entered develop. After the update, check the
device list and remove keys that nobody paired.

After an `Import` exists, a node reads no legacy list again. For one version, older nodes in the same group are
served as follows:

- An older node reads the state and ignores the log, which follows the machine records in the encoding (an
  older reader stops after the fields it knows, as with names and machine records before).
- A new node that holds `group.key` writes, after each change of the log, a legacy list with the members of the
  log under a version above any it holds, and a legacy revocation for each removal it signed. An older node
  follows the group through that list and stays as exposed as in develop.
- A device paired on an older node is not a member for the new ones. Pair from an updated device.
- A legacy revocation signed by a device that is a member of the log takes its target out on the new nodes too,
  without voiding entries. A legacy revocation by a non-member is dropped before its signature is checked.

The version after it drops the legacy list, the legacy revocations and `group.key`.

### Size and cost

The log grows with every change and every `Seen`. An attacker's data costs little before it is refused:

- An incoming entry whose author no entry in its past added is dropped before its signature is checked.
  Entries are taken in the order of their parents, so a key that a dropped entry would add is unknown as well.
- An incoming entry whose author is removed in the receiver's state is dropped before its signature is checked,
  unless it lies in the past of an incoming entry signed by a current member (a member that took it while
  the author was still a member). The witness rule needs no other entries of removed devices.
- Limits: 4096 entries after the last final checkpoint, 512 of them by one author, 64 parents per entry, 1 MiB
  for the encoded log. A state over a limit is refused as a whole, as a state that does not verify is now.
- The state is computed once per merge that adds entries and is kept. `admits()` looks the device up in it and
  verifies nothing. The revocations by unknown keys that develop keeps and verifies on every `admits()` are no
  longer stored.

A member writes a `Checkpoint` when the log has 256 entries after the last final one. The checkpoint is final
when every member of its state has an entry with the checkpoint in its past, and the first such entry of each
member has no entry concurrent with the checkpoint in its past. At most one of two concurrent checkpoints can
be final: one of each member's two first entries comes first and does not hold the other. Once a checkpoint is
final, nothing in its past can change, and a node replaces that past by the checkpoint's state: members,
removed keys, names, machine hints. Entries concurrent with a final checkpoint are refused on arrival. A node
prunes on a checkpoint only after computing its state from its own entries, and a device that joins gets the
log from its introducer from the last final checkpoint on. A member that stays offline holds back every
checkpoint. Its removal releases them, because a device removed later does not count among the witnesses.

### The attacks of the reviews of #131

| Attack | After the change |
|--------|------------------|
| develop: a removed device signs a list with the group key that adds a new key of its own, through a member that was offline at the removal | The group key signs nothing that counts. R's `Add` of a new key is concurrent with r and void (rule 2); entries signed by that key have no authority. M admits the new key until it hears of r, as it admits R. |
| #131, first review, hole 1: a device removed in a later epoch forks the chain at an earlier epoch with that epoch's key, removes the signer of that epoch and wins on every node through an offline member | There are no epochs. R's removal of a device that did not remove it is void (rule 2). A removal of its remover is a counter-removal: void when a witness learnt of r first, otherwise both out (rule 5). |
| #131, first review, hole 2: after a replacement in a group that never rotated, or as the target of the losing remover of two concurrent removals, a revoked device backdates a revocation of its revoker and signs a list under the current key | Times decide nothing, and there is no list to sign. A replacement is a `Remove`, and the backdated revocation is a counter-removal (rule 5). Two concurrent removals of one device both stand; there is no losing remover. |
| #131, first review: `docs/security.md` promises more than the code does | This section lists what stays possible: a counter-removal through an offline member, the group of two, a list forged before the import, and the window before an offline member hears of a removal. The tests below check each claim. |
| #131, first review: `HubKeys::current` in `web.rs` falls back to the old key on a removed device | The hub signs with the device key and makes no code while the device is not a member. |
| #131, second review: a removed device signs a list of an older epoch that adds a new key, and that key signs a competing rotation that wins through an offline member | R's `Add` is void, so the new key has no authority. Its removal of A is a counter-removal by proxy (rule 4): void when a witness learnt of r first, otherwise both out. The new key is not a member in any case. |
| #131, second review: a superseded record signed by such a key removes any member for good and makes every later `rotate()` fail | A removal by a key without authority is void, and nothing rotates. Only a counter-removal of R's remover can stand, under rule 5. |
| #131, second review: a device that is out but still holds the current key adds a planted key through a list of a higher version before the follow-up | Versions outrank nothing. Entries of R after or concurrent with r are void, whenever they arrive. |
| develop, second review: revocations signed by keys outside the list are kept and verified on every `admits()` | Dropped before verification; `admits()` verifies nothing. |

### Tests

Each attack above gets a test that runs it against develop's `GroupState`, where the attack succeeds, and
against the log, where it fails. The attacks on the rotation of #131 have no rotation to run against in
develop; their tests run the develop form of the same step (a list signed with the group key, a backdated
revocation). Further tests: two concurrent removals with a witness, with split witnesses and without
witnesses; a member that was offline at a removal and is reached by the removed device first; the import of a
develop state, two imports at once and a forged import; the limits, with a hostile state of the maximum size,
and the time and signature checks a merge spends on it.

## Not covered

- Traffic metadata: device ids at the relay, packet sizes and timing, and the size and the times of
  the peer list blob on the git host (its content is encrypted).
- The content of snapshots on the session remote (see above).
- A device that holds the group key or a device key: whoever holds a member's key is a member. A removed
  device keeps the group key; see Removing a device for what it can do with it.
- Public relays are run by a third party. A company that processes client code uses its own
  relay (spec section 10, `relay.md`); it changes who sees metadata, not whether content is encrypted.
