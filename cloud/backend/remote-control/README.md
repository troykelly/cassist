# Remote control admission policy

This proprietary hosted policy is the first slice of [remote fleet control](https://github.com/troykelly/cassist/issues/30). It is not a Worker entry point or an engine connector. It makes no network calls, executes no commands and has no local-control or playback dependency. See the [commercial licence](../../LICENSE) and the [control-plane trust boundary](../../../docs/architecture.md#trust-boundary).

Apply [mandatory app WSS routing](../../../docs/ws-routing.md) before dispatch.
Hibernation must not erase durable replay fences or preserve stale authority.
The following command body is not an app transport or a browse envelope.

## Control encoding

The policy accepts one canonical UTF-8 JSON object, at most 256 bytes. Emit keys in exactly this order with no whitespace or escapes: `v`, `control`, `seq`, `expiresAt`, `action`, `target`, then `percent` or `source` if the action requires it. `v` is `1`. `seq` and `expiresAt` are positive safe integers in decimal, without fractions or exponents. `expiresAt` is UTC Unix milliseconds; accepted at most 15 seconds ahead of the trusted admission clock and never at or after expiry. This is a deadline, not proof of when a message was issued. The transport must bound the actual bytes it reads before buffering them, including on error or disconnect; `Content-Length` alone is insufficient. Do not accept compressed command bodies or interpret the bytes as a URL, file path or provider payload.

Each ID is `<kind>_` followed by exactly 32 lowercase hex digits. Format validation does not grant access. The server must provision identifiers independently of user strings or provider identifiers, with 128 bits of cryptographically random data. Source references must resolve at the engine. Valid input never forwards caller-supplied bytes; the policy constructs a fresh typed command from the allowlist. Unknown fields, duplicate keys, alternate encodings, media, free text, arbitrary URLs, telemetry, screens and tunnelling have no accepted representation.

| Action | Target ID kind | Extra field | Minimum tenant role |
| --- | --- | --- | --- |
| `get-speaker` | `speaker` | — | Viewer |
| `get-source` | `source` | — | Viewer |
| `get-mix` | `mix` | — | Viewer |
| `get-session` | `session` | — | Viewer |
| `set-speaker-volume` | `speaker` | `percent`: integer 0–100 | Operator |
| `set-mix-gain` | `mix` | `percent`: integer 0–100 | Operator |
| `pause-session`, `resume-session` | `session` | — | Operator |
| `select-session-source` | `session` | `source`: source ID | Operator |

These are command intents, not implemented engine features. Visibility responses, enumeration and engine execution semantics need their own bounded contracts. No response may carry source metadata, provider strings or media by default.

The [paid remote browse and asset service](../../../docs/remote-browse.md) needs
its own authenticated outbound protocol. It adds no actions, fields, asset
bytes, catalogue data or tunnel permissions to this command channel.

## Authority, replay and dispatch

- Authenticate the caller on the server before invoking `admitCommand`. Pass the verified principal and requested tenant/engine as the scope, never trust identity or entitlement claims from the wire body. The policy matches the principal, tenant and engine against authoritative records and checks ownership of every resource, including the secondary source ID. An operator can only request the listed control actions on the permitted tenant's engine. No staff bypass exists.
- Admission requires explicit opt-in registration, a live tenant membership and entitlement, an authenticated engine-outbound connection bound to that registration, and a live control lease bound to that connection, membership and entitlement. A missing registration means off. Missing billing/access data, expiry, a revoked device and store errors fail closed for remote control only. Telemetry has no dependency on these records. The billing adapter must derive entitlement from verified server-side billing state, not the caller. Provision known records and fresh opaque generations outside the admission path; never resurrect a revoked generation, including after reconnect, re-registration, permission regrant or entitlement reactivation.
- Implement `AdmissionStore` with authoritative, consistent state and a single serializable operation per submission. Validate records and sample the trusted clock after contention. Commit the strictly increasing sequence watermark and enqueue the typed handoff together, or commit neither. Persist the watermark even across crashes; do not reset it within a control lease. Gaps are allowed. Retries of a sequence no longer advance the queue. A store error may be ambiguous after commit; do not retry the same intent with a new sequence on that basis. Do not use stale caches, per-isolate memory or an eventually consistent replay store. No production store or in-memory fallback is supplied here.
- At dispatch, re-evaluate against fresh authoritative state with `canDispatch`, atomically claim the handoff and target only the pinned outbound connection. Keep handoffs in admission order per control lease, bound the backlog, and drop stale handoffs. Serialize claim and revocation; authorization cannot recall bytes already released to a connection. The connector and engine must reject stale/authentication-mismatched frames and handle ambiguous delivery without duplicate execution. The policy does not supply network delivery, engine deduplication or strong exactly-once guarantees.
- Report only the policy's coarse status; do not log raw messages, use opaque references as public URLs, or expose why a particular resource was denied. An admitted command means only that the store reports a committed handoff, not that the engine executed it.

## Local verification

From the repository root, run on Node 26:

```sh
node --test cloud/backend/remote-control/policy.test.mts
node cloud/backend/remote-control/policy.bench.mts
```

The tests use synthetic identifiers and an isolated test serializer, with no account, secrets or network calls. They cover every variant, invalid wire classes, body limits, opt-in, role and tenant isolation, separate resource references, expiry, revocation, concurrent replays, storage failure and reconnect. The microbenchmark reports encode-free parse CPU cost and the immediate oversized-frame rejection branch. It is not a Worker, network or persistence measurement. Retained payload per admitted command is one fixed-shape record, with at most three opaque command references and no retained raw input; queue memory bounds require the store adapter. This policy has no media samples, render frames or sinks, so media performance tests do not apply to this slice.

Outstanding before delivery: authenticated engine connection and engine-side execution, Worker and durable storage adapters with real transactional/revocation tests, verified Stripe entitlement, local playback and offline engine tests, packet/destination and failure-path checks with synthetic media, and preview/production integration and recovery via the [release policy](../../../docs/releases.md). No deployable target is added here.
