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
| `--relay public` | `taco-node run` | the public relays of the iroh project; the default |
| `--relay none` | `taco-node run` | no relay; direct paths only (a home network) |
| `--relay https://relay.example.net/` | `taco-node run` | a relay of your own; several URLs separated by commas |
| file `relay` in the group directory | `taco-node run` without `--relay`, and the node inside the Taco app | the same text as `--relay`; an empty file means `public` |
| `network.relay` in `group.toml` or `machine.toml` | the node inside the Taco app, when there is no file `relay` | the same text; the machine's value wins over the group's |

In the app the file is `<config folder>/node/relay`, and `network.relay` is a setting like the others, so
the group's `group.toml` (shared by the devices of the group) can carry it. Without either the app's node uses no
relay (the home network is enough, as before). `taco-node run --relay` wins over the file.

The URL a node attaches to is part of its address. The pairing code carries it, the signed peer list
publishes it (encrypted), and `peers.txt` lines may name it (`<device id> relay=URL`), so a device
that joins with a code needs no relay setting of its own to reach the introducer.

Decision: the default stays `public`. A URL written into the code as the default would send the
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

## The company relay (state of 2026-12-03)

Planned name: `https://taco-relay.object.pl/`. Every name under `object.pl` resolves to the VPS (a wildcard
record), so no DNS change is needed. On the VPS (checked 2026-12-02): the firewall (`ufw`) is on and lets
through 22, 80, 443 (TCP and UDP), 2222, 3478 and a range of UDP ports for the TURN server; 80 and 443 belong to
Caddy, which holds the certificates of all sites.

Done on the VPS: a system user `taco-relay` (no login shell, home `/srv/taco-relay`) and the binary
`/srv/taco-relay/bin/iroh-relay` (1.5.0, built in `rust:1-bookworm`). Nothing listens yet and no existing service,
firewall rule or proxy entry was changed.

Not done: the relay is not started and not reachable. Exposing it needs three additions to a production host,
which were not made without the owner (an attempt to append a block to `/etc/caddy/Caddyfile` was refused by the
session's permission check):

1. A Caddy block for the name, put between `# >>> app taco-relay` and `# <<< app taco-relay` like the other apps, that serves
   `/.well-known/acme-challenge/` from `/srv/taco-relay/acme` and forwards everything else to the relay's HTTPS port:

   ```
   taco-relay.object.pl {
       handle /.well-known/acme-challenge/* {
           root * /srv/taco-relay/acme
           file_server
       }
       handle {
           reverse_proxy https://127.0.0.1:7843 {
               transport http {
                   tls_server_name taco-relay.object.pl
               }
           }
       }
   }
   ```

   Undo: delete the block and `systemctl reload caddy`.
2. One firewall rule for QUIC address discovery: `ufw allow 7842/udp comment taco-relay`. Undo: `ufw delete allow 7842/udp`.
3. A certificate for the relay's own listeners, obtained as `taco-relay` with an ACME client through the webroot of
   block 1 (for example `lego --http.webroot /srv/taco-relay/acme --domains taco-relay.object.pl run`, or `certbot`),
   copied to `/srv/taco-relay/certs/relay.crt` and `relay.key`; `cert_mode = "Reloading"` picks up renewals.

The unit that keeps the relay running:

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

A node then uses it with `--relay https://taco-relay.object.pl/` or the file `relay`.
