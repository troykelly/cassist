# HTTP(S) source ingest · issue #16

The engine source grant is **not** a URL-fetch RPC. A trusted engine-side grantor
must authenticate and authorize the session, approve its initial URL and the
complete origins permitted for redirect, and supply one trusted IP per exact
origin (scheme, canonical host and effective port). Never derive pins from
client-supplied DNS or turn unverified provider metadata into permission; pins
are a decision of trust, not discovery. The constructor is not session pairing
or identity authentication, and the grantor must enforce ownership, lifetime,
destination policy (including any environment-specific local or reserved ranges),
and a global cap on grants and consumers. Private network and loopback origins
are legitimate for approved local sources; no general network access is granted.
No runtime DNS is performed, no alternative addresses and no environment proxies
are consulted. IP literals must match their pin. Wildcards, link-local, broadcast,
multicast and unspecified pins are rejected; scoped addresses are not supported.
A pin must be reapproved when infrastructure changes. This is deliberately not
a DNS refresh, library integration or cloud fallback.

The private `FixedHttpsWave` importer reuses this transport under a stricter
contract: one HTTPS origin, no redirects, private headers or query, and one
complete fixed-length WAV within size, duration and time limits. See the
[live switch contract](../docs/linux-playback-handoff.md#private-switch-from-sealed-file-to-fixed-https-wav).

## HTTP and confidentiality

- Use [WHATWG URL](https://url.spec.whatwg.org/) parsing and joining, plus explicit
  input checks. Only absolute HTTP(S) initial URLs and valid HTTP(S) references
  are accepted, without userinfo, raw whitespace, backslashes or fragments. Limit
  each URL to 4 KiB and each grant to eight distinct origin rules. Authorization
  for redirects covers the complete origin, not path prefixes. A grant provides
  only its initial URL, with no external per-call request parameters.
- Origin checks authorize a network destination, not a resource within it. Use
  the parsed canonical scheme/host/port, not raw string comparisons: WHATWG URL
  normalizes hosts (including case, IDNA, and numeric IP spellings), default
  ports and dot segments. The origin may decode paths differently. Query strings
  are sent as part of the canonical request target; a relative redirect may
  inherit the query (e.g. an empty-path reference), and a new Location may
  supply a different query. Header stripping does not sanitize a URL or stop an
  approved origin from constructing a new target. **Never put provider secrets
  in media URLs**, including signed URLs and tokens in paths or queries over
  HTTPS; use private headers only. A grantor must reject integrations that rely
  on secret-bearing redirect URLs or otherwise guarantee trusted origins never
  emit them. The transport cannot identify arbitrary secrets in URL text.
- HTTP/1.1 GET over a fresh direct connection, no proxy, cookies jar, referrer,
  connection reuse, implicit retry, decompression or forwarding. HTTPS verifies
  the original URL host (not the pin) and certificate chain with explicit
  trusted engine-side DER anchors (up to 256, max 16 KiB each); no insecure mode,
  environment roots, TLS resumption, client certificates or TLS downgrade. Trust
  anchor installation/rotation and certificate policy for actual providers remain
  integration work. Rustls with ring provides classical TLS 1.2/1.3; do not
  infer support for post-quantum exchange. HTTP is cleartext, only appropriate
  for explicitly trusted uncredentialed sources.
- The only private request fields are validated Authorization and Cookie, each
  bounded to 2 KiB and permitted only for an HTTPS initial origin. The one
  exception is crate-private: `authorize_in_the_clear`, for an owner who agreed to
  plain HTTP for one server at a private or loopback address. It follows no redirects. Forward them
  on same-origin redirects, but discard for the entire remaining chain at the
  first origin change, including a return to the original origin. Every hop is
  independently checked against the exact grant, before opening its socket; no
  HTTPS-to-HTTP transition even across approved origins. Follow at most five
  redirects (301, 302, 303, 307, 308), requiring exactly one valid Location. Never
  consume redirect bodies. No response mutation of the grant.
- Use the established Hyper [HTTP/1 codec](https://www.rfc-editor.org/rfc/rfc9112).
  Accept 200 only, no content coding, and exactly one decimal Content-Length or
  one plain `chunked` Transfer-Encoding in **Hyper's parsed header map**. Hyper
  trims field-edge whitespace and applies RFC 9112 precedence: when transfer
  encoding is present it removes Content-Length, so a raw mixed CL+TE response
  may be accepted as one chunked response, subject to the chunked body limit.
  Duplicate lengths (even equal) and comma lists are rejected when visible on
  the parsed map; Hyper may instead reject invalid or conflicting lengths first.
  We do not inspect raw lines or reparse framing; no connection reuse or response
  forwarding occurs. Close-delimited input is rejected because abrupt EOF could
  be mistaken for completion. Invalid framing and premature EOF fail closed. The
  byte ceiling applies to decoded HTTP body data, not framing overhead; don't
  equate fetched bytes with codec completion or presentation evidence. No range,
  seek, manifest/segment, ICY or media codec support in this transport slice.
- Response headers, redirects, provider URLs, transport errors and private
  fields are not exposed to the consumer or the receiver. Use category-only
  errors. Do not enable HTTP/TLS dependency wire tracing, raw request/response
  logging or dumps containing source settings in a production integration. No
  network request, body, or header goes through cassist cloud.

## Ingest, cancellation and cost

`HttpSource::open` and `SourceRead::read` run only on an I/O and timer-enabled Tokio
runtime outside render. They own and poll the connection directly: no detached
worker task, channel of media, background DNS or asynchronous queue. One live
stream per grant; concurrent opens fail `Busy`. The grantor configures an open
deadline spanning all hops, per-read deadline, and body byte cap. Both deadlines
must be positive and no larger than 30 seconds. Each read uses caller-owned
memory, max 16 KiB; no successful read exceeds the remaining allowed body. HTTP
buffer maximum is 32 KiB with up to 64 response fields; the decoder may retain a
bounded pending frame. TLS buffers, TLS config/trust anchors, runtime scheduling
state, OS socket buffers and allocator overhead are additional. Dropping the
stream closes the connection; EOF or failed read releases socket and permit.
Revocation wakes polled open/read immediately and closes them on failure; idle
streams must be dropped by integration. A canceled read future does not publish
partial data; the owner should drop the stream when abandoning a read. Read
completion linearizes against revocation; downstream work/queued samples still
require retirement by the owner. No retry/backoff scheme or absolute idle-stream
lifetime is provided. Do not install an unbounded number of grants in a service.

Pass only completed decoded PCM with its original content epoch to the existing
render boundary once a decoder integration exists. On gaps maintain programme
silence and timeline. This code does not modify the render path nor conflate EOF,
seek, errors or bytes received with confirmed content progress. Live/hardware
buffer sizing, jitter, A/V, device output, physical drift and synchronisation
remain unqualified.

## Dependency decision and verification limits

Select low-level Hyper + Tokio rather than a general-purpose redirect/proxy/
cookie client to retain direct destination binding, response isolation and task
ownership. Use `url` rather than handwritten URL canonicalization, and
`tokio-rustls` with ring rather than custom TLS or native OpenSSL dependencies.
No optional compression, system proxy, logging, client pool or HTTP/2 features.
The lock metadata was reviewed: HTTP and Tokio MIT, rust-url and rcgen tests
MIT/Apache-2.0, rustls Apache-2.0/ISC/MIT, ring Apache-2.0 AND ISC, downstream
MIT/Apache/ISC/BSD/Unicode-3.0 terms. Preserve upstream notices in future release
artifacts; no external codec, SDK, media, or release target introduced. Synthetic
tests use generated short-lived certificates and local loopback only.

### Measured on constrained Linux ARM64

The ARM lab ran the release-profile `url_source` suite and five repetitions per
`url_source_cost` variant (Rust 1.100.0, LinuxKit 7.0.14 ARM64, affinity CPU 0,
512 MiB process virtual-address limit). Each trial transferred 64 distinct 2 MiB
objects on one connection at a time, using a same-process synthetic TCP server.
The direct baseline skips validation, framing, deadline and cancellation machinery;
it reads an exact fixture head and is not a usable HTTP client.

| Median, 128 MiB total | Direct fixture | Bounded HTTP |
| --- | ---: | ---: |
| Wall time | 18.911 ms | 23.222 ms |
| Process user + system CPU | 20.994 ms | 25.166 ms |
| Process peak RSS | 11,140 KiB | 11,140 KiB |
| Application request bytes | 3,776 | 5,888 |
| Application response head bytes | 2,816 | 2,816 |

Bounded HTTP added 33 application bytes/request in that fixture (origin port and
`Accept-Encoding: identity`). RSS includes the test runner/server; two bounded
trials peaked at 11,240 KiB. Peak RSS is not an allocation count; fixed per-stream
state includes the boxed transport/driver, Hyper buffers and retained frame. TLS
and redirects add a fresh connection/handshake per hop and were not throughput
benchmarked. The ARM64 release `timeline` test executable was 1,178,952 bytes
before and 1,188,960 bytes after (GNU `size` summed text/data/bss: 800,866 and
800,850 bytes); it does not use ingest. The `url_source_cost` executable with a
linked ingest path and test server was 2,992,520 bytes (2,083,548 by `size`). These
are not shipped binary sizes or Pi Zero 2 W measurements.

`bin/check`, all 11 URL loopback regressions under the ARM lab, and offline
release test executable links for ARM64 and x86-64 Linux passed. The two Darwin
cross-checks from Linux stopped in the ring C build without Apple SDK headers.
The existing macOS CI lane must verify native tests and both target builds;
there is no asserted local macOS link or runtime result.
