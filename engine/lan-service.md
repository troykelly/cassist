# Local HTTPS pairing and native app transport

`cassist_engine::lan_service::LocalService` owns one pre-bound TCP listener, one
provisioned TLS identity, and one [process-local authority](lan.md). It serves
`POST /v1/pairing` and bearer-authenticated `GET /v1/capabilities` per the
[v1 control contract](../api/v1/README.md). There is no implicit listener,
plaintext fallback, public grant or revocation route,
account, media, outbound request, multicast discovery, or browser surface.
A second port that only redirects to HTTPS is [separate](acme.md).
The Linux and macOS [development foreground child](foreground.md) can host the base
service using already-authorized private provisioning from its supervisor.

## Opt-in stopped sessions

`start_with_sessions` additionally takes immutable, engine-resolved target and
source IDs. Base `start` has no stopped-session routes. The
process-local control owner stores actual stopped session intent and a bounded
queue; it does not instantiate a PCM owner, reserve outputs, or invoke a source.
List, snapshot, stopped status, change pages, create, retire, and queue edits
use the existing v1 routes. `queueEditing` can be available; `sessionControl`,
seek and presentation evidence remain unsupported. Playback commands do not
commit, and status reports no selection, generation or presentation evidence.
There is no source discovery or provider resolution in this increment.

Administration can share a session read-only. Operations require complete
current target and queue-source visibility; edits also check the prospective
source. Holds the authority lock before the session lock through preparation or
commit, never across awaits or render work. A change advances the revision and
bounded event ring together; a scope replacement rotates validators without
adding an event. Cursors are reader/session-specific, authenticated with an
instance secret. Retrying a committed write also checks the original ACL
references. Removal and retirement do not erase these replay checks.

The immutable catalogue has at most 64 targets and 128 sources. At most 32
sessions hold up to 128 entries each; change pages hold up to 32 invalidations
from a 128-boundary ring. Replay holds at most 1,024 compact records, 64 per
controller, for ten minutes. A record retains a typed digest and catalogue
bitset, not a request body, queue copy or private provider data. No new
dependencies, render-path work, media buffering or transport connections.

## Trust and ownership

The process owner must transfer a dedicated listener, not a descriptor shared
with a proxy, accept loop, or port-sharing group. The owner may keep a copy, as
systemd does for a listener that it passes, if nothing accepts on it or shuts it
down while the service runs. Only the player can also listen on
[every address](#on-every-address). `start` rejects wildcard,
multicast, mapped IPv6, and public interfaces. It accepts explicitly bound
loopback, private IPv4, unique-local IPv6 and link-local interfaces. An IPv6
link-local listener must include a nonzero interface scope ID in its local
socket address and use a canonical DNS origin with the matching certificate
SAN, SNI and Host. Unscoped link-local sockets and all link-local IPv6 literal
origins (including literals with no zone) are rejected. The local interface
scope never forms part of the trusted origin or the handoff.
DNS resolution and firewall rules are deployment responsibilities, not proof of
identity. Do not forward the listener across a WAN or terminate TLS elsewhere.

The canonical HTTPS origin fixes the effective port and, for IP origins, the
listener IP. DNS origins require their configured name in SNI. IP origins do
not accept SNI, except for [the owner's own name](acme.md), which has a certificate and
key of its own. Each HTTP `Host` must match the canonical authority or that name, independent
of TLS; `Origin` and cookies are rejected. The service verifies leaf DER,
SAN, and key match at configuration. The dates of the leaf refuse nobody: whoever
connects judges them, or looks at the key alone. Neither the key nor the origin
can change on a running instance. The leaf can be renewed for the same key. The handoff includes the SHA-256 fingerprint
of the exact leaf DER SPKI, never a value learned from discovery or client input.
The client must independently authenticate the entire envelope, then verify the
TLS version, key possession, name, and pin before sending either secret. It ignores the
dates of the certificate. A pin in the envelope does not authenticate the envelope itself.

### On every address

The player can listen on `[::]` or `0.0.0.0`. Then the service decides for each connection,
before TLS, whether the sender is at home. It knows the network cards from the kernel, and
believes nothing that a client says. Being at home allows only a handshake: every request
still needs its pairing.

| Sender | At home? |
| --- | --- |
| This computer | Always |
| Private IPv4 or unique local IPv6 | In a network that a real card is directly connected to, unless a more exact route leads elsewhere |
| Link-local | On the card that it came in by |
| Public IPv6 | Within a directly connected prefix of 64 bits or longer, at an address of that same card, if the card has a private address and no public IPv4 address |
| Public IPv4 | Never |
| Behind a router, tunnel, mobile card or container bridge | Only in a network that the owner added |

- Everybody else is disconnected without an answer. If the cards cannot be read, only this
  computer gets in, also if the owner added networks. `status` says so, and the engine tries
  again by itself. A card whose kind cannot be told is not at home: only this computer gets in over
  it. A bridge, bond or team with such a part, or with a tunnel or a modem beside the home, stays
  closed as a whole, because all behind it are in one network. Virtual machines and containers in
  it are fine. **A VPN of the "tap" kind there, such as OpenVPN with tap or ZeroTier, counts as
  home,** because the system does not tell it from a virtual machine; its members still need a
  pairing. With a card that is not at home for such a reason, a neighbour on another card in the same
  network can be shut out too. `status` names it (`network_card_unclear`), or says
  `home_network_unknown` if no other card is at home. If all cards are known and none is at
  home, it says `no_home_network`. If a card of the home has no private address that stays, for
  example without its cable, it says `no_private_address`: then no new device can be paired. A home
  whose router gives only public IPv6 for a while also reads `no_home_network`; that passes with
  the first private address.
- New connections are judged by the present network. An open one ends once its sender has
  not been at home for 30 seconds, so a short loss of the network ends nothing.
- The owner can add only private networks: inside 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16 or
  fc00::/7, or a part of 100.64.0.0/10 from /16 on. If one is removed, connections from there
  end at once, unless something else lets them in. **No command or page can add one yet.**
- Refused senders are counted by network (/24 or /64) for a day, at most 32 networks. All
  public ones are one number. No address is kept.
- Each address has a certificate of its own, all with the same key, so the pin stays right.
  None names another address. At an address without one, such as a link-local one, only the
  owner's own name works.
- `Host` must be one of the present addresses in its one spelling, or that name.
- Addresses follow the network without a restart. Certificates of temporary addresses are
  only in memory. The others are stored, so that browsers do not warn again after a restart.
- New devices get the address from before while this computer still has it, else a private
  IPv4 address, else a unique local IPv6 one. Without any, there is no pairing code. If that
  address changed while the engine ran, a restart can go back to the older one while this
  computer still has both. Both work. If the older one is gone, the note `address_changed`
  also appears for devices that were paired after the change and are fine. It can also appear
  for a device that was paired at the new address while that change was still being saved, and
  it can be missing if an address goes away in the middle of a start.

- With `0.0.0.0`, or if the kernel has no IPv6, only IPv4 addresses answer. A listener from
  systemd for IPv6 alone is refused.

Known limits. In the first three, somebody could try a handshake, and still needs a pairing:

- A rented server whose card has a private IPv4 address and a public IPv6 network, but no
  public IPv4 address, looks like a home.
- A VPN set up by hand, whose routing table is asked first and has only a default route, is not
  noticed. Its devices count as home if they have addresses of the home network.
- All real cards count together for private addresses: somebody in the network of one is at home
  at the address of another too.
- With Tailscale and a subnet route that contains the home network, or with more than 10,000
  routes, somebody at home may not get in.

A trusted process-owned caller is the only recipient of the administration
handle. Authenticate and authorize the local operator before invoking it. An
issue call supplies explicit permission and ACL, then returns a separate local
revocation ID and zeroizing JSON bytes for the independently authenticated
handoff. Local binding replacement invalidates recovery immediately. Local
revocation does not depend on a valid wall clock and does not stop playback.
HTTP has no access to administration methods. The authority lock covers
redemption/recovery, live bearer checks and preparation of the corresponding
results. Bytes already authorized and handed to the transport cannot be recalled
by revocation; any later check sees the revocation. Restart, rebind, identity
change and shutdown discard all credentials and issue a new instance ID; no
state persists or recovers across restart, except for
[stored player pairings](#stored-player-pairings). No body, token, pin, client address or
request target is logged by the service. Wiping adapter buffers is best-effort;
TLS and JSON libraries may have internal copies.

For the private engine-owned WAV transaction only, a fixed-size authority
index holds weak output-fence references. Grant/controller revocation, binding
replacement and one-shot request expiry retire only eligible precommit work;
the canonical commit atomically transfers the registered fence out of
credential ownership. Credential loss still blocks later receipt release, but only
resource-owner loss, explicit stop or service-wide unsafety retires an active
output. Shutdown closes all such registrations immediately. Closing send
admission is synchronous; the single owning worker must await the drain event
outside the authority lock before acknowledging a terminal transition. No
worker activation or new LAN command is installed by this integration.

## Stored player pairings

On Linux, `bind_with_pairings`, and `start_with_pairings` for a listener that is
already open, keep `local_player` controllers in a private
directory, so their tokens survive a restart. Every other constructor keeps all
state in memory. Grants, receipts and controllers with other rights are never
stored. A player token can open the app socket and read its own capabilities,
which name no session, target or library. Every other route answers `404`, and
[the socket](#player-controllers) otherwise offers only the player. An invalid token gets
`401`. The [authority notes](lan.md#stored-controller-records) describe the
store, the time that it counts and its failures.

Nothing waits for the disk on the control thread. Each of these uses threads of
its own, so a disk that hangs delays no other request, no expiry and no
revocation:

- **Pairing.** At most two wait for the disk. A third gets `429`. Invalid
  grants, replays and grants that are not stored need no place. A retry waits for
  the save of its own grant that already runs, and takes no place either. After three
  seconds the client gets `503` with `Retry-After`, and the save goes on.
- **Revocation.** `revoke_grant_saved` and `revoke_controller_saved` refuse the
  token and close its sockets before they return. At most two saves wait, apart
  from the pairings. The result is saved, not saved, or saved in a directory that
  the path no longer leads to. Limit the wait for it, and until then show
  "revoked, not saved". Repeating a revocation saves again. If the list no longer
  names the controller, `save_pairings` does so instead. Offer that only then: it
  revokes nothing, so a controller that is listed again must be revoked again.
- **Retries.** Once a minute, one thread retries what is not saved.
- **Shutdown.** `shutdown` saves a last time and waits up to three seconds until
  the directory is free. Dropping the service does neither.

### Known limit: helpers of the same user

The service does not protect the key and the store from other processes of its user. The
[local player](../docs/local-player.md#limits-of-ffmpeg-and-aplay) closes its state directory and
starts `ffmpeg`, which parses files that nobody has checked, with a filter for system calls.
A taken-over `ffmpeg` can then see the names in that directory, but reaches nothing inside.
It cannot use a socket or start a process, also not through systemd or D-Bus, and it cannot
change a file. The commands for pairing ask for something that it cannot do. On a system that
has no such filters, the service does not start, and `ffmpeg` runs without one, unless a key
lies open: then no music plays.

`aplay` gets only decoded sound. It has a filter too, and the same holds for it, with one gap:
it must open the sound card for reading and writing and map it, and a filter cannot see which
file is meant. So a taken-over `aplay` can change existing files that its user can read and
write, and memory that running programs share. What it leaves there may later run without a
filter, open the directory again, and read or change the key and `controllers.json`. The
installer's service makes the home read-only against that. It can also record from a microphone.

With a device that does not begin with `plughw:`, `aplay` has no filter, and the service does
not start. Every other program of this user can reach the key at any time. The checksum does not
help, as [the store's limits](lan.md#stored-controller-records) say. Switching core dumps off
protects only the memory of the player.

So the owner must be told to turn this on only with files from trusted sources. After a
suspicion, only a new key helps, and every client must drop the old pin: the
[owner's guide](../docs/local-player.md#if-the-key-may-be-known-to-others) has the steps.

### What the owner should see

`pairing_health` never waits for the disk, and holds no secret or client data:

| Field | Tell the owner |
| --- | --- |
| `unsaved_removal` | A revocation is in effect, but a restart may bring the controller back |
| `save_error` | Why the save that ended last failed. It is tried again if something is still unsaved |
| `saving_for` | More than a few seconds: the disk hangs. Includes saves that the service makes by itself |
| `restart_needed` | Nothing is saved any more. No retry helps: start the player again, then check the list and revoke again |
| `waiting` | How many pairings and revocations wait for the disk. If it stays above zero without `saving_for`, opening the directory again after a save hangs: a storage fault too |
| `was_off_since` | By the clock, the player was off for more than 7 days. If an old copy of the folder was put back, removed devices can be in the list again |
| `failed_pairing` | Why the last pairing failed: for example `pairing_save_no_space`, or `pairing_no_place` if all 32 places are taken |

Until the first complete save, a full disk shows as `pairing_save_unknown`. Use
`StoreError::no_space` to recognise it.

### A pairing without an answer

After a `503` or a lost reply, a pairing may still complete. The same grant and
nonce recover the token within 60 seconds of its completion. A client that does
not retry, such as Home Assistant, should say: "Pairing was not confirmed and may
still complete. Remove this pairing on the player, then pair again with a new
code."

The owner finds it in `paired_controllers`, newest first, and can compare its
grant ID with the code just issued. It appears only once it is saved, so an empty
list does not prove that the pairing failed. Revoke the old grant ID before
issuing a new grant. That works at any time, also while the save still runs.

### Directory still locked

The error of `shutdown` holds a `PairingShutdownError`. It says separately whether
the service failed, whether the last save failed or is not confirmed, and whether
the directory is still in use. If the disk hangs, the old process may keep the
directory locked until it ends. The next start then fails with `pairing_store_in_use`. Either another
player uses the directory, or the old process has not fully ended. The local
service stays off. Local playback does not need it.

- Check for a second player, and check the storage. Once the old process has
  ended, start again. If it cannot end because the disk is stuck, the disk must
  recover, or the machine must be restarted.
- Do not replace or delete the directory. The pairings would be lost, and the old
  process would still use the old directory. A reset does not help either: it
  fails in the same way.

## Bounds and interoperability

One control thread and one current-thread reactor run off the render path.

33 app sockets are possible: one for each of the 32 devices that can be paired, and one
more. Connections that have proved nothing yet do not count among them, and have places of
their own, so sockets never keep a pairing out:

- **8 for this computer,** which others cannot take.
- **2 for each address of a paired device,** which nobody else can take, not even another
  paired device. An address counts if a device showed a valid token or was paired there in the
  last 30 days. Each device has two such addresses at most. A third one takes the place of an
  older one only while that holds no connection. They are forgotten when the device is removed.
- **64 for everybody together.** One address holds at most 6 of these without a request, before
  or after the handshake; a further one ends one of its own. If all are taken, one without a
  request ends, of the address that holds the most.
- Once a request has begun to arrive, its connection is never ended for another one, or a
  client could not know whether its pairing code was used. "Arrive" means that the engine has
  read a byte of it. At most 8 of these for each address; a further one is closed without an
  answer, before anything of it is used.
- Every connection is accepted at once and then waits for its turn, 5 seconds at most: 32
  handshakes begin in any second for each of the groups strangers, paired devices and this
  computer, and 8 for each address of the first two. Only then the time for the request begins.

The answer to a whole pairing request may take 5 seconds longer than the time for the request,
so it always has at least 5 seconds, however late the request came.

How one connection ends is never a matter for the others. The service ends by itself only if
its listener cannot be used any more, or if a fault left the shared pairings half changed. The
player then starts it again, and `status` says so meanwhile.

A place is never a right. **Known limits:**

- Eight addresses that send slow requests hold all 64 shared places. New devices are then kept
  out while that lasts, and so they are if silent connections come from very many addresses.
  One guest can have many addresses, above all with IPv6.
- Who uses the address of a paired device shares its two places. That device can then be kept
  out. Others can only be delayed by a few seconds, because paired devices share their turns.
- Nobody is known after a restart, and a phone is a stranger again when its address changes.
- Devices behind another router share one address, and so its places.
- Accepting has no limit of its own, so a very fast flood costs CPU. That is not measured.

**Memory, measured on ARM64 in a debug build with both ends in one process,** so each figure is
too high for the engine alone: 178 KB for an idle app socket, 15 KB for a silent connection. In
all: 5.9 MB for 33 app sockets, and 3.1 MB for 200 places, if 64 addresses are known. TLS can
hold up to 64 KiB of an unfinished handshake for each, so 13 MB for 200 is the worst case there
(calculated). Kernel buffers are not in it, nor up to 32 connections that are just closing.

After failures of accept, at most 32 attempts are made in any rolling second. Transport errors/timeouts are possible without an HTTP
reply. There is no unbounded application accept queue. A five-second monotonic
deadline covers TLS and HTTP including the upgrade response; ordinary HTTP also
finishes its response and TLS shutdown in this budget. It begins with the turn of the
connection. Only a pairing has five further seconds for its answer, once its request is whole. Idle authority maintenance runs once
per second. Shutdown stops accept, drops the listener, cancels the connection
tasks, and joins the worker. If the owner keeps a copy, new connections then wait
unanswered until a service starts again or the owner closes it. Time limits bound application work; they are not
real-time OS scheduling guarantees or upstream network protections.

Accept can fail for one connection. Such a failure drops that connection and
counts as an attempt; connections that succeed do not. When descriptors or memory run out, the
next attempt waits 250 ms. Neither wait delays shutdown, expiry, revocation or
connections already accepted, and an idle listener has no retry timer. Only an
accept error that describes the listener itself ends the service. The per-platform
classification is in `src/lan_service/accept.rs`. Unknown OS errors are treated
as belonging to one connection.

While a resource shortage or an unrecognised error lasts,
the service stays alive but may accept nobody; the owner is not notified.

Rustls offers TLS 1.3/1.2 with a full handshake on each connection, no session
storage, tickets, or early data. HTTP/1.1 uses one request per connection. No
keep-alive, pipelining, chunked uploads, compression, or proxying. The only
upgrade is the native app endpoint described below.
The parser limits a header to 8 KiB, 32 fields, and a 1 KiB target. It requires
CRLF, origin-form target, exactly one matching Host, and unambiguous lengths.
The implemented pairing request is closed UTF-8 JSON, limited to 4 KiB. Two
bounded wiped byte buffers can coexist briefly when a pairing body starts in the
header buffer (12 KiB per connection or 2.4 MiB over 200, excluding worker,
request structs, TLS and OS buffers). Responses are fixed small JSON or closed
RFC 9457 problems, never cached, and never echo input. Unimplemented paths do
not parse or commit control writes. The capabilities response has no visible
resource IDs and marks every defined feature `unsupported` in the base setup.
Opt-in capabilities may expose ACL-visible target IDs. The required session and
queue integers are protocol maxima, not available capacity.

The generated Python contract client exercises the compiled listener via an
IPv4 loopback fixture, real TLS and a separately provisioned synthetic leaf.
The fixture calculates the pin independently via OpenSSL and checks it before
use; it is neither an SDK nor a general pin-only TLS transport. Rust integration
checks DNS SAN/SNI and IP origins, parser rejection, concurrent idempotent
pairing, mismatched nonce, bearer checks and revocation, deadlines and teardown.
Remaining scope: production operator authorization and handoff, deployment and
local exposure qualification, discovery, client protected storage, complete
playback-backed session lifecycle, graph authorization and replay, client reconnect/resnapshot,
and real-client/physical-Pi acceptance. No product-wide v1 conformance claim.

## Native app WSS

Native clients can upgrade `GET /v1/app` over the same listener and identity
with subprotocol `cassist.app.v1`. They must independently verify the pinned
TLS identity before sending their paired Bearer header. The server rejects
missing or duplicate credentials, compression/extension offers, mixed
subprotocols, and HTTP body framing. It sends one `hello` and implements only
`engine.capabilities` with the same response body and access as HTTPS, and
`library.providers`, `library.roots`, and `library.children` when the library
catalogue is configured. Other registered library reads remain unsupported.
Independently negotiated session watches can push authorized changes. The
[direct command binding](../api/app-wire/session-commands.md) accepts only
enqueue, move and remove on the stopped session owner; no playback, seek,
presentation evidence, position proofs, relay, or automatic HTTP fallback.
The shared authority and session locks fence the CAS commit; a command cannot
await or start detached work. WSS duplicate keys (including cross-transport
reuse) never replay a receipt. If an accepted edit loses its receipt to an
expiry, revocation, disconnect or backpressure, treat the outcome as unknown.

33 sockets globally and one per controller can be upgraded, with one active
request per socket, or four with the player extension. At most 32 sockets can have a watch, of sessions or of the player, because
only a socket with a watch may stay silent. So a silent client cannot hold the last
place for more than a minute. This limit of the service is below the 64 watches of the
protocol. A further `session.watch` or `localplayer.watch` gets `rate_limited`. A
controller whose watch ends keeps its seat for 5 seconds. Sockets start no threads. With the player extension, 33 take at most
16.5 MiB for payloads, without TLS and kernel buffers. No requests wait for capacity. Sockets without active
watches close after 60 seconds without application traffic. This is not a reconnect trigger: clients
must not add background reconnects, polling, or keepalive workarounds. The only
exception is for a client that negotiated `Cassist-Local-Player: 1` and had a live
player watch with this same pairing: it may reconnect under the
[local player reconnection rules](../api/app-wire/local-player.md#reconnection).
Separately, both peers use
[kernel TCP keepalive](../api/app-wire/local-player.md#connections-and-vanished-clients)
on every connection that negotiated that header, from the first one on and with or
without a watch. Polling and application keepalives stay forbidden there too. The
engine sends such a client a WebSocket ping only when its controller asks for another
connection, to find out whether the old one is still in use. The
control owner fences each binding;
local revocation or binding replacement wakes and closes an affected socket.
Controller monotonic expiry has a one-shot deadline. Existing authority
maintenance can also invalidate expired bindings; there is no periodic
per-socket backend or authentication call. A nonblocking TLS write poll is
ordered under the control authority lock and rechecks expiry, binding, and
request deadline; no guard persists across a pending write. A result that
cannot be sent immediately closes the connection instead of queuing it.

The codec reassembles one message (8 KiB maximum including all fragments).
Request JSON has a 4 KiB raw body cap, depth 32, and at most 2,048 value nodes.
The input adapter timestamps the first decrypted byte, exposes no read-ahead
to the codec, and caps framing at five seconds and 16 KiB wire bytes per
message, including interleaved control frames. This deliberately trades CPU
for deterministic timestamps without a competing frame parser; a TLS read
can still buffer a record, not make one kernel call per byte. A socket closes
after more than 32 delivered messages in a one-second window. The write codec
cap is 68 KiB plus 256 framing bytes; actual capability replies are bounded by
the compact fixed schema and the 64-target catalogue. No render objects,
workers, or media allocations are added. These protocol limits do not include
TLS record storage or kernel socket buffers.

### Player controllers

The engine keeps opaque identifiers for each
player controller in memory: at most 4,096 and 2 MiB of names for each of 33
controllers, and 36 MiB for all, with an allowance of 400 bytes for each identifier.
About ten controllers with full tables need that much. If it is not enough,
controllers without a connection lose theirs first. Then the longest unused go, but no
controller goes below 1 MiB this way, and the longest folder list needs less. They survive a reconnect, and end with a revocation, an expiry, a
changed binding or this process. At a limit the longest unused goes first.

A socket whose upgrade offers exactly `Cassist-Local-Player: 1` gets TCP keepalive:
a probe after 15 seconds without traffic, then every 5 seconds, and a failure
after three. Linux also limits unacknowledged data to 30 seconds. If all
of this could be set, an engine on Linux echoes the offer, also without a player and for
a controller without the right. On other systems the player cannot run, and nothing is
echoed. Other sockets are unchanged.

On a socket without that echo, a player controller gets these answers:

| Request | Answer |
| --- | --- |
| `engine.capabilities` | Its own capabilities |
| `library.providers`, `library.roots`, `library.children` | `not_found` |
| `localwave.metadata.v1` | `not_found`, or `capability_unsupported` if not offered |
| `session.watch`, `session.command`, library reads that are not implemented | `capability_unsupported` |
| `localplayer.watch`, `localplayer.browse`, `localplayer.command` | `capability_unsupported` |
| Any other operation | `unsupported_operation` |
| A malformed request, or an invalid body of an enabled operation | `invalid_request` |

The engine does not echo its offers of session watches or commands, because that
would reveal whether sessions exist.

On a socket with that echo, for any controller and whether or not the engine has a
player:

- There are four places: one browse, one command, one `stop`, and one other request,
  which can be a second `stop`. More gets `rate_limited`.
- A `stop` drops every earlier `play` of its controller that the player does not have
  yet, also one of an earlier connection. It never waits for storage. It waits only
  for the answer to an earlier `stop`.
- Unfinished storage calls and unanswered commands count until they really end, also
  after a reconnect. Nothing else is kept after the connection.
- Requests of the base protocol work as on any other socket, one at a time. Without
  the `local_player` right, or without a player, the player operations answer
  `not_found`.
- A connection keeps the list of the last folder for five minutes, or until its next
  browse without a cursor. Further pages come from that list, not from storage.
- A connection can have one player watch. Nothing polls: the player wakes it. It sends
  at most one event per second, and none before the last one is acknowledged. After 10
  seconds without that it ends. An open watch turns off the idle limit.
- The player right is checked when a snapshot or page is made, and again when it is
  written.
- More than 24 browse requests in a second get `rate_limited` and keep the held list.
  The limit of 32 messages of any kind, which ends a connection, applies as well.
- Every command gets one final reply while the connection and the authority last.
- Payloads have a budget of 512 KiB for each connection, reserved before the work
  starts. Room for two `stop` commands is always kept.
- The right, the time left and a newer `stop` are checked in the same step that gives
  a command to the player, with the authority locked.

## Opt-in provider reads (internal increment)

`start_with_catalogs` can take a process-local `LibraryCatalog` of at most 16
explicit Emby/Audiobookshelf account mappings. Each holds a privately provisioned
adapter and 1–64 upstream root IDs. `AccessList::with_library_accounts` grants
specific local aliases to a controller; omission denies all. Nothing on the wire
configures providers or expands grants. Read-only controllers can browse their
own grants. Session sharing gives no provider access. Account credentials and
origins stay in the adapters. They are never taken from LAN requests.

The listener serves provider discovery, current allowlisted roots and **direct
children of library roots only**. Each child request rechecks current root
membership, then uses typed provider checks for the direct listing. The LAN
authority is checked before any provider call, between root and child reads, and
before committing a response. Authority and render locks are not held over
provider I/O. No library snapshot or item cache is retained. Secrets and parent
bindings protect scoped references and cursors; replacing a controller binding
invalidates its existing view. Cursors expire within five minutes on a monotonic
clock and the full ordered display projection must match on every continuation.
After local authority and reference checks, impossible cursor encodings, ages
or offsets return `cursor_expired` before competing for a provider permit. The
offset check uses public page boundaries (32 for roots; 32, 64 or 96 for
children), never a private account's row count. Plausible continuations still
require provider reads and full validation, including a fresh expiry check.

A scope must fit in one validated upstream response (at most 100 child rows).
The service pages that bounded response 32 rows at a time; larger or
unverifiable scopes fail as `503 unavailable`, never empty/truncated success.
The capability exposes provider discovery for explicitly granted accounts;
the browse hint is `unavailable` because complete navigation is not shipped.
Descendant navigation, selection, search, details, playback integration, artwork
and progress are not enabled. Display fields are allowlisted; unsafe or absent
titles render as `Untitled`, and every `artworkId` is null.

For Emby, direct child titles on HTTPS and paired WSS also fall back to
`Untitled` when they contain the enclosing root ID. This matches the literal,
case-sensitive ancestor checks for nested music rows and Audio detail. A short
opaque ID can match incidental text (for example, `1` in `1984`); the service
withholds the title rather than guess where an identifier ends. This does not
change the row's identity, navigation or detail eligibility.

Provider work has two in-flight grants globally, no wait queue, a three-second
request deadline inside the listener deadline, and the adapter's own transport
and response-size limits. Each child request fetches roots once and a single
child listing; Emby verifies expected server identity before each authenticated
call. There is no implicit provider fan-out. Direct paired WSS uses the same
typed handlers, not an HTTP request created from the client body. Providers are
local configured aliases only; their opaque references and cursors bind to the
controller, current ACL revision, service instance and the individual WSS
connection. HTTPS references cannot cross into WSS, and reconnect requires
fresh provider and scope references. Do not replay reads across route changes.
No cloud or HTTP fallback occurs.

The WSS request budget includes upstream work. The socket task polls a single
read future while receiving local cancels and revocation notices. Cancellation,
expiry, socket close and service shutdown drop the future, including its
bounded provider transport and permits, rather than spawning detached workers.
Provider I/O never holds a LAN authority lock. The shared two-permit provider
limit applies across HTTPS and WSS. Recheck the binding before emission.

For large-scope v1 continuation, prefer a verified provider catalogue revision
or a bounded materialized index with a pinned generation and independently
validated current membership/permissions. Do not infer a revision from a count,
an offset, or a repeated adjacent row. If an offset-only provider cannot prove
v1 consistency, negotiate a separate non-snapshot WSS browse mode: bind cursors
to the authenticated view, root/parent, stable sort and bounded window; detect
observed boundary changes and duplicate/reordered rows, expire on mismatch, and
declare that undetectable concurrent changes may skip rows. Expose no total or
completeness claim; distinguish verified end from capacity and stale state.

## Third-party review

Locked runtime libraries include rustls 0.23.49 (Apache-2.0, MIT or ISC),
tokio-rustls 0.26.6 (MIT or Apache-2.0), and Tokio 1.54.2 (MIT), aligned with the
URL input transport. Ring 0.17.14 (Apache-2.0 **and** ISC, plus the crate's
packaged BoringSSL and other-bits notices) is the same classical TLS provider;
there is no additional crypto backend in this slice. rustls-webpki 0.103.17
and untrusted 0.9.0 use ISC. `httparse`, `serde`, `serde_json`, `idna`,
`x509-parser` and its ASN.1/DER parser crates are MIT or Apache-2.0. ICU4X and
several support/data crates use Unicode-3.0; `unicode-ident` includes Unicode
terms in addition to its selectable source license. `memchr` may use MIT;
`zmij` is MIT.

`rcgen` 0.14.12 and its ASN.1 writer `yasna` 0.6.0 (both MIT or Apache-2.0, MIT
selected) are runtime dependencies on Linux only, so that the local player can make
its own certificate. No other package becomes new at run time. Of the features of
`rcgen`, only `ring` is on, so it uses the crypto provider that the engine already
has. There is no second one, and no PEM code. The engine makes and signs with its own
ring key, and `rcgen` only encodes: only the tests let it make synthetic keys. The
feature is on for both, so that building the tests does not change the engine they
check. On other systems it remains a test dependency.

`sd-listen-fds` 0.2.0 (MIT or Apache-2.0, MIT selected) is a runtime dependency on
Linux only. It takes over the listener that systemd passes to the local player, which
needs unsafe code that the engine forbids in its own source. It has no dependencies.

`seccompiler` 0.5.0 (Apache-2.0 or BSD-3-Clause, Apache-2.0 selected) is a runtime
dependency on Linux only. It limits the system calls that `ffmpeg` can make for the
local player, which also needs unsafe code. It depends only on `libc`.
It trusts the numbers it is given, so the player first checks that they are open.

The raw WebSocket codec pins `tokio-tungstenite` and `tungstenite` 0.30.0,
with TLS, compression and their HTTP upgrade features disabled. Ring's existing
SHA-1 primitive is used only for the RFC 6455 upgrade challenge, not identity
or bearer authentication. The codec logs frame data at trace level upstream;
the engine compiles its entire `log` facade out and asserts that configuration.
Enumerate the final target closure and supply original applicable license and
copyright texts before an executable release. This branch does not publish an
artifact or change release authority.
