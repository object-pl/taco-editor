# Running a relay of your own

Devices of a Taco group find each other through a relay when no direct path exists (a tablet on
mobile data, a node behind a router that blocks UDP, a browser, which cannot send UDP at all).
The relay forwards QUIC packets of connections that are encrypted end to end; it sees device ids,
packet sizes and timing, not content (`docs/security.md`). Taco uses the public relays of the iroh
project unless it is told otherwise. A company that handles client code runs a relay of its own, so
that this metadata stays with the company.

## Choosing a relay

| Setting | Where | Meaning |
|---|---|---|
| `--relay public` | `taco-node run` | one public relay of the iroh project (`euc1`), the same for every device; the default |
| `--relay public-nearest` | `taco-node run` | all public relays of the iroh project, each device on the one with the lowest latency; devices of a group can end up on different relays |
| `--relay none` | `taco-node run` | no relay; direct paths only (a home network) |
| `--relay https://relay.example.net/` | `taco-node run` | a relay of your own; several URLs separated by commas |
| file `relay` in the group directory | `taco-node run` without `--relay`, and the node inside the Taco app | the same text as `--relay`; an empty file means `public` |
| `network.relay` in `group.toml` or `machine.toml` | the node inside the Taco app, when there is no file `relay` | the same text; the machine's value wins over the group's |

In the app the file is `<config folder>/node/relay`, and `network.relay` is a setting like the others, so
the group's `group.toml` (shared by the devices of the group) can carry it. Without either the app's node uses the default `public`
relay, as `taco-node` does (before 2026-12-05 it used none, so a tablet away from the home network reached nothing). `taco-node run --relay` wins over the file.

The URL a node attaches to is part of its address. The pairing code carries it, the signed peer list
publishes it (encrypted), and `peers.txt` lines may name it (`<device id> relay=URL`), so a device
that joins with a code needs no relay setting of its own to reach the introducer.

## Pairing through the relay

"Pair a device" in the editor and in the tray pairs through the relay by default. While the code is
shown, the device runs an iroh endpoint of its own for that code, attached to the relay of the table
above (the file `relay` of the node's folder, else `network.relay`, else `public`), and the code names
the endpoint (`node=`) and the relay (`relay=`). "Join a group" dials it through the relay in the code;
its own setting is used only for a code that names no relay. Nothing on the device that shows the code
listens on a port, so no firewall rule is asked for. This is what lets a tablet away from home (for
example on mobile data, or behind a VPN client that routes the home network) join a Windows laptop at
home, where the local network path below is blocked by the firewall.

The local network path (TCP, `lan=` in the code) runs at the same time, for two devices on one network
without the internet; the first path that answers wins and a failure of one does not stop the other
(`docs/security.md`, "Pairing in the editor and the tray"). With `none` in the file `relay` or in
`network.relay` no endpoint is started: the code names the TCP port alone (`lan=`), and pairing works only
where the joining device reaches that port. A browser pairs differently: with the code `taco-node` writes to `pair.code`, through
the node's own endpoint (`docs/web.md`).

Decision: the default stays `public`, which is one fixed public relay (`euc1`) and not the nearest of four. A relay only delivers to clients attached to it, so two devices that each pick the nearest one reach each other only when they pick the same, and on a link whose latency jitters (satellite, mobile) a device switches its relay every few seconds and the relay recorded in the address of the others is wrong half the time. A node also tries its own relay for every peer, next to the one recorded for the peer. A URL written into the code as the default would send the
metadata of every installation through one company's server, and a relay costs bandwidth. A group
that wants its own relay writes the URL into `network.relay` of its group settings, or into `relay` once per device
(or into the `--relay` of the node's service).

`--paths relay` (`taco-node run`) removes the IP transports from the endpoint, so that every
connection of this node goes through the relay. It is for tests and for a network that blocks UDP, and
needs a relay.

## The relay server

The server is `iroh-relay` of the iroh project, version 1.5.0 for iroh 1.5 (MIT or Apache-2.0):

```
cargo install iroh-relay --version 1.5.0 --locked --features server
```

A binary built on a new distribution needs a new glibc; building in a container of the server's age
(`rust:1-bookworm` runs on Ubuntu 24.04) avoids that. One configuration file, tested on 2026-12-02
with a self-signed certificate (HTTPS, the relay endpoint and the QUIC listener all came up; a client
that trusts the certificate is needed to go further):

```toml
enable_relay = true
http_bind_addr = "127.0.0.1:7880"        # with `tls`, only the captive portal is served here
enable_quic_addr_discovery = true        # lets nodes learn their public address, which direct paths need
enable_metrics = false

[tls]
https_bind_addr = "127.0.0.1:7843"       # the relay itself; a reverse proxy on 443 forwards to it
quic_bind_addr = "0.0.0.0:7842"          # UDP; the only port that has to be open to the world besides 443
cert_mode = "Reloading"                  # reads the files again when they change
manual_cert_path = "/srv/taco-relay/certs/relay.crt"
manual_key_path = "/srv/taco-relay/certs/relay.key"

[limits]
accept_conn_limit = 20.0
accept_conn_burst = 40

[limits.client.rx]
bytes_per_second = 2000000
max_burst_bytes = 8000000
```

Notes from running it:

- A browser needs `https://` on a name with a certificate that browsers trust, so the relay is behind
  a reverse proxy on port 443 (or has the port itself). QUIC address discovery needs a certificate too.
  Without `enable_quic_addr_discovery` the relay works for relayed traffic only; nodes then learn no public
  address from it and direct paths rely on addresses they already know.
- The relay takes only `http://` or `https://` URLs; `Own(urls)` in `taco-net` parses them (`RelayChoice::parse`).
- `access.allowlist = ["<device id>", ...]` (the hex device ids of `taco-node id`) limits the relay to
  the listed devices; a device not on it is refused at the relay and its calls end with "no answer". Tested
  on 2026-12-02 with two nodes of one group: both listed, the call went through; only one listed, the call
  failed. The list is read at start, so a new device needs a restart. `access.shared_token` does not work with
  Taco 0.1: the relay wants the token in the query of the URL or in a header, and iroh 1.5 does not send the
  query of a relay URL (tested: with the right token in `relay=http://host/?token=...` the node was still
  refused). `access.http` (an HTTP service that decides) was not tried.
- Per-client limits (`limits.client.rx`) bound what one device can send; without them anyone who knows the URL
  can use the relay as a free pipe.
- The relay keeps no state worth backing up: no keys, no content.

## The company relay

`https://taco-relay.object.pl/` has run since 2026-12-03 on the company VPS (`iroh-relay` 1.5.0, built in
`rust:1-bookworm`). Every name under `object.pl` resolves to the VPS through a wildcard record, so no DNS entry was added.

| Part | Where on the VPS |
|---|---|
| binary and configuration | `/srv/taco-relay/bin/iroh-relay`, `/srv/taco-relay/relay.toml` (the file shown above, `access` left out), owner: the system user `taco-relay` (no login shell) |
| service | `taco-relay.service` (the unit below), `Restart=always`, listens on `127.0.0.1:7843` (HTTPS) and `0.0.0.0:7842/udp` (QUIC address discovery) |
| HTTPS on 443 | a block `# >>> app taco-relay` in `/etc/caddy/Caddyfile` that forwards to `https://127.0.0.1:7843` with `tls_server_name taco-relay.object.pl`; Caddy obtains and renews the certificate |
| certificate of the relay's own listeners | `/usr/local/sbin/taco-relay-certs` copies the certificate and key that Caddy keeps for the name to `/srv/taco-relay/certs/relay.crt` and `relay.key`; `taco-relay-certs.timer` runs it daily (`taco-relay-certs.service`, `Persistent=true`); `cert_mode = "Reloading"` picks the new files up without a restart |
| firewall | `ufw allow 7842/udp comment taco-relay` (IPv4 and IPv6); nothing else was opened |

The unit:

```ini
# /etc/systemd/system/taco-relay.service
[Unit]
Description=Taco relay (iroh-relay)
After=network-online.target
Wants=network-online.target

[Service]
User=taco-relay
ExecStart=/srv/taco-relay/bin/iroh-relay --config-path /srv/taco-relay/relay.toml
Restart=always
RestartSec=3
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=/srv/taco-relay

[Install]
WantedBy=multi-user.target
```

Undo, in this order: `systemctl disable --now taco-relay taco-relay-certs.timer`; delete the Caddy block between
`# >>> app taco-relay` and `# <<< app taco-relay` and `systemctl reload caddy`; `ufw delete allow 7842/udp`; remove
`/etc/systemd/system/taco-relay*`, `/usr/local/sbin/taco-relay-certs` and `/srv/taco-relay`; `userdel taco-relay`.
Devices that name the relay then fall back to nothing (a node with `relay=https://taco-relay.object.pl/` has no other relay),
so groups that use it need `network.relay` or `relay` changed first.

Access: the relay is open to anyone who knows the URL (no `access.allowlist`; the owner decided on 2026-12-03). Protection is the per-client
limit (`limits.client.rx`, 2 MB/s, bursts of 8 MB) and the connection rate limit; the VPS has a large transfer allowance and the
owner watches the usage. Content stays end-to-end encrypted, the relay sees device ids, packet sizes and timing. A device id list
(`access.allowlist`) can be added later at the price of a restart for every new device.

Checked on 2026-12-03 (`docs/internet-check/company-relay/`): `cargo test` from the Linux laptop on a VPS node and from the Taco app on
the tablet, both ways of a session handover, and the web build in headless Chromium, all with this relay on both sides. Every
node logged `path to <device>: relay relay:https://taco-relay.object.pl/`; in auto mode the call moved to `direct` within 0.2 s,
and the addresses a node published included its router's public address with a port that is not its local one, which a node learns
only from QUIC address discovery (UDP 7842 on the relay). With `--paths relay` the path stayed on the relay for the whole run.
Times next to the public relays' are in the README of that directory: the same within a second or two, except the session
handover (21.2 s against 9.6 s), which does not use the relay.

Which relay a group uses: the settings of the company's groups carry the company relay, in `group.toml` (shared by the devices of
the group, read by the node inside the Taco app):

```toml
[network]
relay = "https://taco-relay.object.pl/"
```

A headless `taco-node run` reads no `group.toml`; it takes `--relay https://taco-relay.object.pl/` or the file `relay`.
Decision (owner, 2026-12-03): company groups use this relay, because the metadata of client work then stays on the company's machine;
the default in the code stays `public`.
