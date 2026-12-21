# Optional direct local WAVE metadata · v1 binding

Use the [base app wire](README.md) on the independently pinned, authenticated
native direct `/v1/app` connection. The client offers exactly one
`Cassist-Local-Wave: 1` upgrade header. The implementing engine echoes exactly
one such header on the same accepted upgrade. Header names are case-insensitive;
the single parsed value must be exactly `1`. Missing, duplicate, malformed or
unsolicited offers or echoes do not negotiate this extension. On an otherwise
valid base upgrade, a duplicate or malformed optional value does not fail the
upgrade; the engine omits the echo. Never enable this extension on a remote
binding or a stale connection. The usual `cassist.app.v1` subprotocol
and verified direct `hello` are unchanged. There is no new capability field:
the exact echo negotiates the wire version only and never advertises that a
workload exists or that the caller may read it. The echo must not depend on
workload presence, Read scope or any resource state.

## One scoped read

The only operation is `localwave.metadata.v1` using the existing correlated
`request`/`result`/`error` envelopes. The [closed request body](local-wave.schema.json#/$defs/request)
is `{}`: the server, not the client, selects the one locally configured binding.
The [closed result body](local-wave.schema.json#/$defs/result) contains only:

| Field | Meaning and bound |
| --- | --- |
| `channels` | PCM channels: `1` or `2` |
| `sampleRateHz` | Frames per second: `1`–`192000` |
| `frameCount` | Total sample frames, not samples or bytes: `1`–`67108864` for mono, `1`–`33554432` for stereo |

These are unsigned decimal JSON integer tokens, not fractions, exponent
forms, strings or booleans. The frame limits correspond to at most 128 MiB
of 16-bit PCM data. They are wire ceilings, not an assertion that a file at
the ceiling passes other startup limits. Example synthetic exchange:

```json
{"type":"request","id":1,"op":"localwave.metadata.v1","timeoutMs":1000,"body":{}}
{"type":"result","id":1,"body":{"channels":2,"sampleRateHz":48000,"frameCount":96000}}
```

Return only the immutable metadata snapshot validated at startup from the
manager-supplied WAVE backing. Do not scan, open or read files per request.
Do not return tags, file names or paths, URLs, contents, digests, aliases,
IDs, provider details, or playback, session or queue handles. This read
does not open a playback session or change any state. The HTTP API, shared
operation registry, and legacy capabilities remain unchanged. There is no
remote dispatch, HTTP endpoint, polling, forwarding or fallback.

## Authorization, errors and release

The authenticated controller must have separate, explicit manager-approved
Read scope for the exact active local binding. Neither a valid bearer, an
empty ACL, another resource scope nor Control alone grants this read. Startup,
header negotiation and a restored configuration do not issue authority.
An implementing direct peer returns `capability_unsupported` for the exact
operation without negotiation on a valid base request. With negotiation, a
nonempty body returns `invalid_request`. With a valid negotiated request, an
absent, mismatched or unauthorized binding returns the same `not_found`;
there is no separate resource-existence probe. A base peer that does not know
the operation can return `unsupported_operation`.

Recheck current authority and the exact binding before releasing protected
data. Use the existing connection, instance, correlation, deadline and
cancellation fences. Expiry or revocation of the bearer after upgrade closes
without protected payload. Cancellation before release must not later publish
the result; a result already released cannot be recalled. The client rejects
payloads without a live pending request for this operation on the negotiated
connection, drops late or cancelled replies, and does not replay on a new route.
