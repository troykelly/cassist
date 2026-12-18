# Local HTTPS pairing and native app transport

`cassist_engine::lan_service::LocalService` owns one pre-bound TCP listener, one
provisioned TLS identity, and one [process-local authority](lan.md). It serves
`POST /v1/pairing` and bearer-authenticated `GET /v1/capabilities` per the
[v1 control contract](../api/v1/README.md). There is no executable, implicit
listener, plaintext fallback, HTTP redirect, public grant or revocation route,
account, media, outbound request, multicast discovery, or browser surface.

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
with a proxy, accept loop, or port-sharing group. `start` rejects wildcard,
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
not accept SNI. Each HTTP `Host` must match the canonical authority, independent
of TLS; `Origin` and cookies are rejected. The service verifies leaf DER,
validity, SAN, and key match at configuration. Neither the key nor the origin
can change on a running instance. The handoff includes the SHA-256 fingerprint
of the exact leaf DER SPKI, never a value learned from discovery or client input.
The client must independently authenticate the entire envelope, then verify the
TLS version, key possession, name, validity, and pin before sending either
secret. A pin in the envelope does not authenticate the envelope itself.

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
state persists or recovers across restart. No body, token, pin, client address or
request target is logged by the service. Wiping adapter buffers is best-effort;
TLS and JSON libraries may have internal copies.

## Bounds and interoperability

One control thread and one current-thread reactor run off the render path. At
most eight accepted connections can have application work concurrently, and at
most 32 are accepted in any rolling second. Excess demand waits in the bounded
OS listen backlog; transport errors/timeouts are possible without an HTTP
reply. There is no unbounded application accept queue. A five-second monotonic
deadline covers TLS and HTTP including the upgrade response; ordinary HTTP also
finishes its response and TLS shutdown in this budget. Idle authority maintenance runs once
per second. Shutdown stops accept, drops the listener, cancels the connection
tasks, and joins the worker. Time limits bound application work; they are not
real-time OS scheduling guarantees or upstream network protections.

Rustls offers TLS 1.3/1.2 with a full handshake on each connection, no session
storage, tickets, or early data. HTTP/1.1 uses one request per connection. No
keep-alive, pipelining, chunked uploads, compression, or proxying. The only
upgrade is the native app endpoint described below.
The parser limits a header to 8 KiB, 32 fields, and a 1 KiB target. It requires
CRLF, origin-form target, exactly one matching Host, and unambiguous lengths.
The implemented pairing request is closed UTF-8 JSON, limited to 4 KiB. Two
bounded wiped byte buffers can coexist briefly when a pairing body starts in the
header buffer (12 KiB per connection or 96 KiB over eight, excluding worker,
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
`engine.capabilities` with the same response body and access as HTTPS. Library
reads are not enabled. There are no events, mutations, relay, or automatic
fallback to HTTP or another origin.

Two sockets globally and one per controller can be upgraded, with one active
request per socket. No requests wait for capacity. Idle sockets close after 60
seconds without application traffic. The control owner fences each binding;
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
`zmij` is MIT. `rcgen` (MIT or Apache-2.0) is only for synthetic test keys.
The raw WebSocket codec pins `tokio-tungstenite` and `tungstenite` 0.30.0,
with TLS, compression and their HTTP upgrade features disabled. Ring's existing
SHA-1 primitive is used only for the RFC 6455 upgrade challenge, not identity
or bearer authentication. The codec logs frame data at trace level upstream;
the engine compiles its entire `log` facade out and asserts that configuration.
Enumerate the final target closure and supply original applicable license and
copyright texts before an executable release. This branch does not publish an
artifact or change release authority.
