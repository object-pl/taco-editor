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

A device is removed from another device of the group: in the Group panel, select the device's row and press
"Remove {name} from group..." (the button names the device, for example "Remove tablet from group..."; the
palette command is "Group: Remove the selected device from the group"), or run
`taco-node group remove NAME|ID --group-dir DIR`. `taco-node group list` prints the members (name, short id,
whole id, this device marked "(this device)") and after them the removed devices, each marked
"(removed YYYY-MM-DD)" with the date of the revocation in UTC; the panel lists members only. Both ways ask
first and name the device. The device that removes signs a revocation of the other key with its own
key and, in the same step, replaces the group key (`GroupState::remove_device`, see Rotating the group
key below), and saves both to `group.state`; a node running on that folder takes a file written by
`taco-node group remove` over within a second. A device does not remove itself: it leaves ("Leave this
group"), which deletes its own membership files and tells nobody.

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
  peer lists it decrypted, and the group key of the epoch before the removal. Taco cannot take any of this
  back.
- Access to the session remote, if its git credentials work there: the remote is a git server with its own
  accounts, and the snapshots on it are plain git objects (see Session remote). Change the token of the
  remote when the device is lost; the key rotation does not touch git credentials.
- A device that has not heard of the removal yet (offline at the time) still admits it, until it talks to a
  device that has the revocation. In that window the removed device can hand it a device list signed with
  the old key; the list counts there until the rotation arrives and is dropped then (see below).
- On such a device, also a rotation of its own made with an old key. When that rotation removes a device
  that signed a rotation the group made later, the device that took it keeps it and drops out of the group
  (the worst case, under Rotating the group key).

What it no longer has: a group key that counts on a device that has heard of its removal. The new key is
sealed only to the devices that stay, a list signed with an old key is ignored by every device that has the
rotation, and nothing the removed device signs (a revocation, a new name, a list, a rotation of its own, at
any epoch and with any time on it) is kept by them.

A node that the removal leaves without the current key also stops pairing browsers: it removes `pair.code`
and makes no new code, since no code it makes could be accepted (`web.rs`, `PairHub`).

Before round nine the group key was the open end: a removed device could sign, with the key it kept, a list
with a higher version that added a new key of its own, and a member that was offline at the removal would
take that list and pass it on. The rotation below closes that way.

### Rotating the group key

**What the group key does.** The group key signs the device list and the machine records, and a grant
seals it to a device that joins. Nothing is encrypted with it: session documents and the peer list are
encrypted to the device keys. A new group key therefore protects what is signed from now on and has
nothing to re-encrypt. Data encrypted before the removal was readable by the removed device then and
stays so; encrypting it again would not take that back.

**The group id stays.** `GroupId` is the public key of the first group key. Refs
(`refs/taco/<group>/...`), the folders of the node, pairing codes and machine hints are derived from it.
A rotation does not change it: the id becomes the name of the group and the anchor of a chain of keys.
Moving the refs to a new id would need a second, unsigned step on the git host, could leave half the refs
behind when a push fails, and would buy no security, because a node checks signatures against the key
of the current epoch, not against the name. The git host and the relay keep seeing the same id.

**The rotation record.** `KeyRotation` in `taco-identity`:

| Field | Meaning |
|---|---|
| `group` | the group id |
| `epoch` | 1 for the first rotation, then 2, 3, ... |
| `previous`, `next` | the public key it replaces and the public key of the new group key |
| `by` | the device that rotates |
| `removed` | the devices this rotation takes out for good: the device being removed, any device revoked earlier, and any device a superseded rotation removed (below) |
| `revocations` | for each device of `removed`, a revocation of it signed by a device of `parent` that no earlier rotation removed |
| `parent` | the device list as `by` held it, signed by `previous` |
| `shares` | the new secret, sealed (age) to each device that stays, one share per device |
| `at` | the time, for display only |

The record is signed with the device key of `by` and endorsed with the old group key (a second signature
over the same bytes). The new device list, with its version one higher than `parent`, is signed with the new
key, and the machine records are signed again with it. A state holds the chain of rotations; epoch 0 is
the group id itself.

**Who may sign it.** The group key alone is not enough, because the removed device has it. A rotation is
taken only when `by` is in `parent`, is not in its own `removed`, and is not removed by an earlier rotation
of the chain, and when each device it removes has a revocation in `revocations` signed by a device of
`parent` that no earlier rotation removed. A node also refuses a rotation, at a fork or as an extension
of its chain, that a device it holds as gone signed. The revocation rule does not stop a device that was a
member at that epoch, since it can sign the revocation itself; it makes every removal name the device that
asked for it. The removed device can still sign a rotation with its own device key and a group key it held;
what keeps that rotation out is the rule for competing rotations below.

**What changes with the epoch.**

- A device list counts only when it is signed by the key of the current epoch. A list signed by an earlier key
  is ignored, whatever its version: this closes the way in described above.
- A device that a rotation removes stays removed. Its revocations are not kept and its name records do not
  count.
- The time on a revocation plays no part. A revocation counts when its signer is in the list, is not removed
  for good, and every revocation of the signer was signed either by the device it revokes or by a device
  that a counted revocation puts out. A revoked device therefore revokes nobody except the device that
  revoked it, whatever time it writes, and two devices that revoke each other are both out. Until round
  nine the revocations were taken in the order of their times, which the signer chooses, and a revoked
  device could revoke the device that revoked it with an earlier time and stay in.
- A revocation is only a short step. Every way Taco revokes a device (removing it, replacing it at pairing)
  rotates in the same step, and a device that is out with no rotation behind it (a revocation from a node of
  an earlier version, or the target of a superseded rotation) makes every admitted device that holds the
  current key rotate once more (`GroupState::follow_up`, started by the node on every change of the state).
- Machine records count only under the current key; the rotation signs the existing ones again.

**How a device gets the new key.** The shares travel inside the group state, so the new key goes wherever
the revocation went: in the hello the nodes exchange, merged and saved to `group.state`. A device that was
offline takes it over when it next talks to any device that has it; the person does nothing. A device
decrypts its share when it needs the key (pairing, removing) and checks that the secret matches `next`. A
device paired after the rotation gets the current key in the grant, as before. No git ref and no new pairing
are involved. Until a device hears of the rotation it stays on the old epoch: it still admits the removed
device and signs nothing with the new key, and it sees no difference. A device that hears of a rotation
which leaves it out (it was removed) finds no share for itself and is not admitted under the new list. The
node log says when a new key is taken over ("group key: a new key was taken over (epoch N); this device's
share opens"). `group.key` on disk keeps the key the device was given; the current key is worked out from
it and the share whenever it is needed (`GroupState::group_key`).

**Competing rotations.** Two chains that agree up to some epoch and then part. A node compares the two
branches from the first epoch where they differ to their ends, not only their first rotations, because a
device removed in a later epoch held the keys of the earlier ones and can start a branch at any of them.
A node that holds branch X and hears of branch Y

1. keeps X when a rotation of X removes a device that signed a rotation of Y, at the fork or later, or when
   the node holds a signer of Y as gone. This covers the removed device that rotates with an old key: X
   removed it, in the epoch of the fork or after it;
2. takes Y when the same holds the other way round, and takes a longer chain that extends its own unless
   rule 1 refuses it;
3. when both hold, keeps X and logs the conflict ("group key: refused a key rotation of epoch N by ...");
4. when neither holds (two members removed two different devices at the same time), takes the branch whose
   first rotation has the smaller pair (signer id, new key), the same on every node, and keeps the first
   rotation of the other branch as superseded. A superseded rotation is checked like a rotation of the chain
   and must have lost on the order alone; what it removed is gone for good at once, so the device it removed
   signs nothing that counts from then on. That device still holds a share of the winner's key, so every
   admitted device that holds the key rotates once more on top of the winner (`GroupState::follow_up`).
   When several do it at the same time, their rotations meet under rule 4 again and remove the same devices.

**The worst case that remains.** A device removed in epoch N held the keys of epochs before N. With a
modified Taco it can start a branch at an earlier epoch K and remove there a device that signed a rotation
of the group after K. A device that never heard of epoch N, and that the removed device reaches before any
other device of the group does, takes that branch under rule 2, since it has no reason to refuse it. When it
later hears of the group's chain, each branch removes a signer of the other, and under rule 3 it keeps the
branch it holds. It then follows a key the removed device holds and is refused by the rest of the group. Its
log and the logs of the devices that meet both branches name the refused rotation, the device no longer
connects to the others, and it has to leave and pair again. This needs a modified Taco on the removed device,
a device of the group that has not heard of the removal and still admits the removed key, and that device's
address. Every device that heard of epoch N first refuses the branch, whatever epoch it starts at
(`a_device_removed_in_a_later_epoch_cannot_fork_the_chain_at_an_earlier_one`). A branch of the removed
device that removes no signer of the group's chain loses everywhere under rule 1.

A smaller window of the same kind follows two removals at the same time. Between the merge that supersedes
one rotation and the follow-up rotation, which takes seconds when the devices are online, the device the
superseded rotation removed holds a share of the current key. A device that has heard of the superseded
rotation refuses any rotation it signs; a device that has not may take one, and then meets the follow-up
under rule 3.

**Removing a device** signs the revocation and the rotation in one step, in the Group panel and in
`taco-node group remove`; the confirmation says so in one sentence. It is not a separate action or an
option: a removal without a new key leaves the removed device a key that signs lists, and the rotation costs
one share per device and nothing from the person. A device that does not hold the current group key (a
device enrolled by hand with `taco-node enroll` before any rotation, which got no grant) cannot rotate and
is refused with a message that names the devices that can; after the first rotation every device that stays
has a share. A device that joins again from the machine of an earlier one (the replacement asked about
during pairing) replaces the group key too, also in a group whose key never changed: the old device key is
revoked, the new one added and the key rotated in one step (`GroupState::replace_device`), and the grant
carries the new key. Until round nine a replacement only revoked the old key, which kept a group key that
counted and could sign a list or a backdated revocation of the introducer.

**Limits.**

- A device paired on one side while another device removes and rotates on the other side, with no
  connection between the two, is in the list of the old epoch only. When the rotation reaches the
  introducer, that list is replaced by the list of the rotation and the new device falls out; it pairs
  again. The node logs "this device has no share of it" on such a device.
- Of a branch that loses under rule 4 only its first rotation is kept as superseded. The removals of its
  later rotations are not final at once; their revocations travel with the state, and the follow-up rotation
  makes them final.
- Two devices that revoke each other with no rotation between are both out, so a revoked device that has
  not been removed by a rotation yet can take the device that revoked it out with it. Taco itself never
  leaves such a revocation standing for longer than the follow-up takes.
- A state with rotations is not read by an earlier version (the list does not verify against the group id),
  and a grant of this version is not read by an earlier joining device. Every device of a group needs this
  version before the first removal.

**Tests.** `crates/taco-identity/src/group.rs` (`rotation_tests`): the shares, a list of the old key on the
remover and on a member that was offline (in both orders), a rotation of the removed device with the old key,
two rotations removing each other's signer, a backdated revocation, a rename by the removed device, two
removals at the same time and the follow-up, a chain that does not verify (also a removal no revocation
covers), the machine records and the encoding before rotations. Added after the review of round nine: a
device removed in epoch 2 that starts a branch at epoch 0 with a member offline
(`a_device_removed_in_a_later_epoch_cannot_fork_the_chain_at_an_earlier_one`, which also fixes the worst
case above), a replaced device that backdates a revocation of the introducer and signs a list with the first
key (`a_device_replaced_at_pairing_cannot_backdate_its_way_back_or_sign_a_list`), the target of a losing
removal that backdates a revocation of its remover
(`the_device_the_losing_removal_named_cannot_stop_the_follow_up_by_backdating`), the same device extending
the chain with its share or bringing a lost rotation of its own
(`the_device_a_losing_rotation_removed_cannot_extend_the_chain_or_bring_its_own_lost_rotation`), and the
rule for revocations without times (`revocations_count_by_who_signed_them_not_by_their_times`). `pairing.rs`:
pairing under the new key and not under the old one, and a replacement that rotates. `web.rs`: a removed
node stops pairing browsers (`a_removed_device_stops_pairing_and_makes_no_code_again`).
`apps/taco-node/tests/group_rotation.rs`, nodes on loopback: the rotation on three nodes, a node that was
off at the removal, a list of the old key from the removed device that reaches the offline node first, a
rotation of the removed device with the old key, and the removed machine pairing again from a node that
holds the new key only through its share.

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

## Not covered

- Traffic metadata: device ids at the relay, packet sizes and timing, and the size and the times of
  the peer list blob on the git host (its content is encrypted).
- The content of snapshots on the session remote (see above).
- A device that holds the current group key or the device key of a member: whoever holds a member's key is
  a member. A removed device keeps the key of the epoch before its removal, which no longer counts; see
  Removing a device and Rotating the group key for what it can still do.
- Public relays are run by a third party. A company that processes client code uses its own
  relay (spec section 10, `relay.md`); it changes who sees metadata, not whether content is encrypted.
