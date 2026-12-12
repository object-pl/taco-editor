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

## Membership signed by device keys and the recovery key

Status: the design of round ten. The code follows it in later commits; until it lands, "Removing a device"
above describes what runs.

In develop the device list is signed with the group key, which every device that was ever paired holds,
removed ones included. A removed device can sign a list that adds a new key of its own, and the list reaches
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
words, each fixed by its first four letters): 128 random bits and a 4-bit checksum. The Ed25519 signing key is
HKDF-SHA256 of the 128 bits with the context `taco/recovery-key/1`. A slow derivation is not needed, because
128 random bits cannot be guessed against the public key. The public key is the group id: the name of
`refs/taco/<group>/`, the group in a pairing code, the input of the machine hint. A later round can keep the
recovery key in a passkey or a hardware key (WebAuthn). For that, the member list has a field of further
recovery public keys, empty in this round, through which a list signed by the code can admit a passkey without
a new group.

### The group state

`group.state` holds:

- the member list of the highest epoch, signed by the recovery key: the group id, the epoch number, each
  member (device id, name, machine hint), the devices removed in any epoch so far, and the time the list was
  written (for display);
- the `Add` entries of that epoch, each signed by the device key of a member: the group id, the epoch, the new
  device's id, name and machine hint;
- one name record per member, signed by that member, as in develop.

The members of epoch e are the devices of its list, then every device that an `Add` of epoch e adds when the
author of the `Add` is already a member, repeated until nothing changes. A device in the list of removed
devices is never a member, whatever adds it. An `Add` of another epoch counts for nothing.

The state follows from the data alone: a higher epoch replaces everything of a lower one, and within an epoch
more `Add` entries can only add members. Two devices that hold the same lists and entries compute the same
members, whatever the order of arrival. The one exception is the limit on `Add` entries below.

### Changes of membership

- A group is created with epoch 1. The first device makes the recovery code, derives the key, signs the list
  with itself in it, erases the key and shows the code once.
- Any member pairs a new device: the introducer signs an `Add` with its device key and sends the state in the
  grant, as now (`Pairing::accept` without a group key). `taco-node` adds a device the same way
  (`GroupDir::enroll` signs an `Add` with the device key in place of `state.add_device(&group_key, ...)`).
- A device renames itself with a name record, without the code.
- Removing a device takes the code. The device where it is typed derives the key, signs the list of epoch e+1
  and erases the key (the key and the text of the code are overwritten in memory, `zeroize`). The list names
  the members that stay, as that device knows them, and adds the removed ones to the list of removed devices.
  A device the list does not name is not a member in epoch e+1, whether it was removed by name or not heard
  of.
- A machine that pairs again gets an `Add` as a new device. Its old entry stays until it is removed with the
  code; the pairing dialog says that the old entry is still in the group and offers to remove it.
- "Leave this group" deletes the device's own files, as now. Its entry stays until it is removed with the code.

### Reading a list and an `Add`

- A list of a lower epoch than the one held is dropped before its signature is checked. A list of the same or
  a higher epoch is checked against the group id, one Ed25519 verification, and every device takes it from
  any source: the check needs nothing but the public key.
- A list of a higher epoch replaces the held list, and every `Add` of the lower epoch and every name record of
  a device that is not a member are dropped.
- Two different lists of the same epoch arise when the code is typed on two devices at once. Both are kept
  (at most four per epoch; only a holder of the code can sign one). The members of the epoch are the devices
  in every one of them, and the removed devices are those of any of them. Typed at once to remove X on one
  device and Y on another, the code removes both. The next removal builds epoch e+2 from that intersection.
  The same members written twice give the same result, so the order of arrival does not matter.
- An `Add` is dropped before its signature is checked when its epoch is not the current one, when its author
  is not a member (`Add` entries are taken in rounds, so an `Add` by a device that an `Add` in the same message
  adds is checked after it), when the device it adds is removed or a member already, or when it is held.
- Limits: 32 `Add` entries per epoch for each device of the list, counting the whole tree under it (its own and
  those of the devices it added, and so on), at most 4 lists per epoch, and 512 KiB for the encoded state. An
  `Add` over its tree's limit is refused and the rest of the state is taken. A state over the size limit is
  refused whole. A device that floods fills its own tree only; the trees of the other list devices keep their
  room.
- The members are computed once per merge that changes the state and kept. `admits()` looks the device up and
  verifies nothing. Develop keeps revocations signed by keys outside the list and verifies them on every
  `admits()`; this design has no revocations.

### Where the state lives and how it travels

The group folder holds `device.key` (secret), `group.state` (public: lists, entries and names, no secret),
`group.lock` and `group.inbox/`. There is no `group.key`.

One process writes a group folder: the one that holds an exclusive lock on `group.lock`. A running node takes
it at start and holds it while it runs; the operating system releases it when the process ends, also after a
crash. The editor holds it when no node runs on the folder. A process without the lock does not write
`group.state`: it puts what it made (a list signed with the code, an `Add` from a pairing in the editor, a name
record) as a file into `group.inbox/`, written next to its name and renamed. The writer takes each file within
a second, merges it with the checks above, saves the state and deletes the file. `taco-node group remove`
works that way while a node runs on the folder, and writes the state itself under the lock when none does.
Everything in the inbox is signed and checked like a message from the network. In develop the editor and the
node both write `group.state`, the editor with a plain `fs::write`. In this design every save writes
`group.state.tmp`, syncs it and renames it over `group.state`, and only the holder of the lock signs name
records, so two processes never sign two versions with one device key.

The state travels:

- in the hello between members, whole, as now;
- in the grant of a pairing, to the new device;
- inside the peer list blob on the session remote: the writer puts the current list there, signed by the
  recovery key and inside the encryption, so a member that reads the remote learns of a removal before it
  reaches any device;
- to the browser in the grant and the hello of its node, kept in its storage (`KEY_GROUP_STATE`).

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
the list names them. To keep them out of the list, the removal dialog shows every device added in the current
epoch with the device that added it; the devices in the tree of the device being removed are ticked for
removal. A key R adds after the list was signed is of the old epoch and counts for nothing.

What remains: a member that has not received the list admits R and R's keys until it does, through the hello
of any member, the peer list on the remote or a pairing. R can rename itself to the name of another device, so
the dialog shows the short id, the device that added it and the last contact next to each name.

### Races

- An honest member pairs a device in epoch e while the list of e+1, signed elsewhere, is on its way. The new
  device is not in that list and is out once the member has it. The member says so: "{name} was paired after
  the group was changed with the recovery code on another device, and is not in the group; pair it again". The
  `Add` is not carried into the new epoch by itself, because a carried `Add` could bring back the very device a
  removal meant to drop.
- Two lists of one epoch: the intersection, as above.
- A list of epoch e+1 and an `Add` of epoch e arrive in any order: the result is the list of e+1 either way.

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

Creating a group (the Group panel of the editor, and `taco-node` creating a group folder) shows the code once,
in a window of its own. It shows the 12 words numbered in three columns, says that the code removes devices and
that Taco does not keep it, and asks for it to be written down. "Continue" needs the tick "I have written down
the recovery code" and then two of the words, chosen at random, typed back. Closing the window earlier asks
once more and says that without the code no device can be removed. There is no copy button: a clipboard
history keeps what it gets. Each word is a label in the accessibility tree with its number ("word 3:
absorb"), and the window says that a screen reader will read the code aloud. `taco-node` prints the code once
on the terminal, not into its log, with the same request.

"Remove {name} from group..." in the Group panel opens a window with:

- the devices that leave: the selected one, ticked, and the devices in its tree added in this epoch, ticked,
  each with its short id, the device that added it and its last contact;
- the devices that stay;
- a field "Recovery code", hidden like a password with a "Show" switch. The words are checked while they are
  typed: a word that is not on the list ("word 5 is not on the list"), a wrong checksum ("a word is wrong"),
  and a code of another group ("this code belongs to another group"). On Android the field asks the keyboard
  for no suggestions and no learning, where the keyboard honours it.

"Remove" is enabled when the code checks out. The key is derived, used and erased off the UI thread, and the
text of the field is erased. The list goes to the writer of the folder. The window then says how many devices
have the list and that the others refuse the removed ones when the list reaches them. In the accessibility
tree the field has the name "Recovery code" and the role of a password field, each error is a label next to
it, each device is a check box named after the device, and the whole window works from the keyboard.

`taco-node group remove NAME|ID --group-dir DIR` reads the code from the terminal without echo, or from
standard input with `--recovery-code-stdin` (scripts and tests). `taco-node group list` prints the removed
devices after the members, each with the date of the list that removed it (from #131, `c7167fc`).

### The attacks of the three reviews

Two reviews of #131 and the review of the first draft of this round (`1296e76`):

| Attack | In this design |
|--------|----------------|
| develop: a removed device signs a list with the group key that adds a key of its own, through a member that was offline at the removal | No group key exists. Only the recovery key signs a list, and no device holds it. Before the code is typed R adds keys with `Add` entries of the current epoch; the next list names the members and leaves them out. |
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
| `1296e76`: old revocations come back to life | There are no revocations. The removed devices are listed in each new list and carried into the next, and a lower epoch is never read again. |
| `1296e76`: an offline member is flooded until a limit splits the group for good | The limit refuses new `Add` entries of one tree, not the state; other trees keep their room; lists do not count against it; the next list starts a new epoch with empty trees. A split ends with the list, and while it lasts it concerns only devices in the flooding device's tree. |
| `1296e76`: the result depends on the order of arrival | Higher epoch replaces, same-epoch lists intersect, `Add` entries only add. Order matters only for which `Add` entries over a tree's limit a device holds. |
| `1296e76`: two writers sign with one device key | One writer per folder, by a lock; other processes go through `group.inbox/`; atomic saves. |
| `1296e76`: the costs as described were not the costs of the rules | The costs here are those of the rules above: one verification per new list, one per `Add` that passed the checks before it, one per newer name record of a member. The tests measure them on a hostile state of the maximum size. |

### Tests

Each attack of #131 and of develop gets a test that runs it against develop's `GroupState`, where it succeeds,
and against the new state, where it fails. The rotation of #131 does not exist in develop, so those tests run
the develop form of the step: a list signed with the group key, a backdated revocation. The attacks on
`1296e76` were on a design that was never built; their tests run the same step against the new rules. Further
tests: a stolen device that adds keys before the code is typed and is removed with them; a member offline at
the removal, reached by the removed device first and then by the list through the hello and through the peer
list on the remote; an `Add` of the old epoch arriving after the list; two lists of one epoch; the limits, with
a hostile state of the maximum size; one writer with `taco-node group remove` running beside a node; the code
checked word by word, and the key erased after use.

## Not covered

- Traffic metadata: device ids at the relay, packet sizes and timing, and the size and the times of
  the peer list blob on the git host (its content is encrypted).
- The content of snapshots on the session remote (see above).
- A device that holds the group key or a device key: whoever holds a member's key is a member. A removed
  device keeps the group key; see Removing a device for what it can do with it.
- Public relays are run by a third party. A company that processes client code uses its own
  relay (spec section 10, `relay.md`); it changes who sees metadata, not whether content is encrypted.
