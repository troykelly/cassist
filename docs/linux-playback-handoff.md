# Proposed decision: Linux playback resource handoff

This is a proposed architecture for the first production composition of [#9](https://github.com/troykelly/cassist/issues/9) and [#74](https://github.com/troykelly/cassist/issues/74). It does **not** introduce an executable profile, provision a device or grant, authorize media output, or establish AES67 support. The existing [Linux activation](linux-activation.md), [foreground](../engine/foreground.md) and browse-only profiles remain unchanged. There is no unqualified RTP fallback.

## One supervisor, independent authority and qualification

Extend the existing Linux supervisor and foreground binary, not a second supervisor or media process. The supervisor is the trusted composition boundary for resources it has **already** been authorized to delegate. A private resource handoff may convey those resources; it cannot acquire rights to them. TLS identity, listener configuration, a read grant, provider browse consent, a filename, and successful descriptor validation are not playback authority. The supervisor must authenticate the resource delegation and enforce its scope and lifetime independently of the existing TLS bootstrap. If there is no such delegation, do not offer this profile. No automatic discovery, opening arbitrary paths, privileged reconfiguration, persistent grant, or provider selection is implied.

There are two independent checks before a packet can be admitted:

1. The resource owner explicitly authorizes the exact source, target, graph and route for a bounded lifetime. The LAN controller must independently hold current, resource-scoped `Permission::Control` from a separately authenticated authorized issuer. Use the existing LAN authority and session ownership/revision checks, not a widened foreground read-grant command. Execution ownership does not make the foreground an issuer. No control right follows from activation, the resource delegation, provider access or Home Assistant read onboarding. This decision does not enable control credential issuance.
2. The foreground's trusted clock/route collector independently qualifies the live route and its reference-clock epoch. This is a measured, expiring prerequisite, not a capability inferred from authority, a transport descriptor, or an assertion in a message. Clock loss stops admission even while both grants remain valid.

## Separate, explicit launch profile

Keep the current `CASL` v1 activation record and its two private pipes byte-for-byte compatible. The merged `--supervise` process contract also stays unchanged: only descriptors 0–2, a one-shot credential stream, no resource, grant or readiness protocol. Resources and their authenticated delegation reach the supervisor only through a separately reviewed, explicitly selected supervisor input contract, never through extra inherited descriptors, the credential stream, resource arguments or environment. The proposed Linux playback launch profile has its own opt-in selection and independently versioned resource protocol (version 1 of that **new** protocol, not a new meaning for `CASL` v1 or browse v2). A legacy or unknown child must reject the new launch mode; do not infer it from a descriptor's shape, retry as an older protocol, or add an extra inherited FD to the existing allowlist.

Prefer replacing the two private pipes in this new profile with one inherited, connected, unnamed Unix-domain endpoint on standard input, owned exclusively by the same supervisor and child. All control and resource frames are bounded; Linux descriptor passing (`SCM_RIGHTS`) permits transfer of an owned descriptor without transmitting a pathname or inheriting arbitrary descriptors. The launcher and receiver must qualify safe Rust descriptor adoption, close-on-exec, exact descriptor containment, ancillary truncation and cleanup, with no new `unsafe` in the engine or `/proc` reopening of transferred media. Safe ancillary-data support may need a new or expanded dependency; review the exact Linux dependency closure and its licenses before implementation. A connected Unix endpoint or successful parsing is not authentication: the supervisor is responsible for private endpoint custody and independently authorized delegation. Keep secrets and provisioning off stdout/stderr, command-line arguments and environment values.

Close the exact framing and transport choice (including descriptor/frame association, partial read handling and deadlines) in the implementation review before enabling the profile. Do not add an incomplete parser or placeholder version that appears to accept resources. Receive and validate exactly one bounded, one-shot registration before starting `LocalService`. Build the immutable session catalog from it once. Expiry or retirement leaves the aliases unusable until restart; no catalog amendment, replacement or hotplug messages. The logical handoff consists of:

| Field | Binding and validation |
| --- | --- |
| Activation/registration identity | Fresh, instance-local identity bound to the private launch, one registration generation, and an expiry in the common monotonic domain. Never reused across launches. |
| Source | One transferred read-only regular-file descriptor with stable immutable contents for the lease. The trusted grantor guarantees the contents as well as descriptor custody (read-only access alone does not prevent another writer). `LocalWave::from_authorized_file` validates the actual content off the renderer. Opaque source alias only in the catalog. |
| Target, graph and media profile | One opaque target alias, graph alias and exact source-to-output route, with fresh owner/graph/route generations. First case only: existing direct stereo 48 kHz L16, 48-frame packet stream using a supported matching PCM WAVE source; reject conversion, unknown or incompatible format, rather than inventing a decoder. |
| Egress route | One independently authorized destination, source/interface and scope with a local-link bound (at most one hop). The foreground constructs one dedicated sender using [`Group`](../engine/src/rtp.rs) only after validating the grant and applicable route/clock checks. No arbitrary caller-provided destination, transport redirection or socket reuse. Sender construction and send authorization are separate. No assumption that a multicast group authenticates its audience. |
| Clock resources | Explicit interface identity in the verified child network namespace, expected PHC and a dedicated read-only PHC descriptor for the trusted collector. Both the sender and the collector's exclusive netlink association socket are created in that namespace; do not switch namespaces or admit mismatched descriptors. The collector establishes the live association, clock scale, profile/domain, grandmaster, continuous lock, programme latch and bounded observation uncertainty. No serialized `Capture`, raw kernel timestamp or reported lock flag carries admission authority. |

There must be exactly the descriptors required by the closed versioned schema, in the declared roles, with no unexpected ancillary data or duplicate registration. Validation failure closes all received resources and retires the failed activation. The service/boot acknowledgement means only the exact negotiated boot stage succeeded. Resource acceptance must not be reported as clock qualification, a session start, transmitted audio or receiver presentation. Keep resource details out of LAN responses and logs.

## Ownership and activation

The composition owner constructs a single `SessionCatalog`/private `Registered` mapping from the accepted source/target/graph, not from client strings or the browse catalog. The owner holds source, graph, `SessionOutput`, clock admission, sender and task resources until teardown. Initialize each programme once in its own sync domain, using the known monotonic programme origin; do not derive its frontier from a file offset or reinitialize it on a source change. No device or sender is opened on the LAN request or render thread.

The private WAV composition accepts an already opened, validated `LocalWave` and an already provisioned route. Its catalog and registration must share the same source identity; its sender destination must match the registered transmit description. It checks the existing socket admission before staging and again before the canonical commit, and runs the existing worker and terminal reconciliation. It does not create the authorization that supplies those objects. A separately authenticated manager must still bind the delegation and its monotonic expiry to the process, provision the exact route and clock collector, and revoke the exact resource fence on delegation or route loss even if the owner is blocked in I/O. No foreground invocation, `Control` issuance or inbound play command is exposed by this composition.

The local service's existing one-shot output alarm monitors that immutable resource deadline on its separate control thread. Pending output uses the earlier of the request/credential and resource deadlines; commit drops only the request/credential deadline. Equality is expired. The alarm revokes the exact fence even with an outstanding PCM loan, and the sink still checks expiry before UDP handoff if the control thread runs late. No per-route timer task or expiry polling is added. The worker stops and closes the clock inbox before joining the single decoder loan; the canonical terminal revision follows the join. This bounds retained work, not the time to return from an uninterruptible kernel read.

Before admitting a start, the collector must establish actual qualification for that exact route. The Linux [association and sampling contract](../engine/broadcast-clock.md) provides only raw observations. The collector must use the same verified open PHC throughout, explicitly bind the namespace and interface (name is only a cross-check), detect association or time-base changes and prove the latch/lock/error bounds independently of those observations. Kernel queries may be unsupported; absence of an observation is not compatibility. Retain a bounded lifetime and expiry even during a stalled kernel read. Do not adjust clocks or timestamping settings as an inferred grant. A real `Capture` and `Admission` establish initial qualification before committing the stream; the collector subsequently supplies fresh qualified captures through the same owner-generation `ClockInput` (capacity one, overflow/closure revokes). The coordinator must establish a measured mapping between its `Instant` scheduling origin and Linux `CLOCK_MONOTONIC`; account for its uncertainty rather than assuming equal epochs.

Dispatch a scoped existing play selection through the private transaction (`begin`, off-lock preparation, `commit`, serialized [`worker`](../engine/src/lan_service/sessions/intent/authorized_stream/worker.rs)). The transaction rechecks the live resource and controller authority, revisions, exact registered generation, clock, graph and target at commit. Register the exact active handoff fence with the authority before permitting send. A `Pending` transaction is not a playing session; use the private resolved receipt path, never the existing command-only projection to acknowledge real output that did not start. Avoid holding LAN locks over decode, collection, send or task join. Preserve idempotency. This proposal does not change v1 or its `sessionControl` advertisement: it stays `unsupported` until the public behavior is separately reviewed. On v1, do not expose partial control by advertising `available` and then silently ignoring or redefining commands. Known unsupported commands (including `pause`/`seek` in the first slice) return `409 capability_unsupported` where there is an authorized command route. Initially scope the owner to one start, inspect and resource stop lifecycle; decide the public command/capability contract before exposing it. `commandedState` and resolved receipts are not presentation evidence.

The single-profile worker continues using its existing bounded decode loan, programme-frame packet window and [send schedule](../engine/session-output.md), with a direct nonblocking `MulticastSender::send_packed` handoff. Late packets catch up in order at a bounded minimum spacing and only inside their windows. No additional encode, media queue, unspaced burst, padding of a discarded partial final packet, retries outside the window, or cloud media path. A route requiring physical scheduled egress must obtain a separately qualified egress mechanism and error bounds; a successful synchronous UDP handoff proves only kernel acceptance, not wire time, lock, physical playout or progress. Do not enable the qualified route without that timing evidence.

### Private same-source seek in the owner

The private composition can carry one affirmative internal seek decision into
the same paced owner. There is no production manager issuer, public command,
or grant here. A running start, read grant, or past receipt is not the decision.
Current Control, exact registered source, and resource lease must all still
qualify. The source must be the same kernel-sealed WAV accepted by that owner;
an ordinary read-only descriptor, matching format, or memory WAV is insufficient.

The decision names a future packet boundary on the existing programme and an
independent content frame. A scoped seek-only helper reads two complete 48-frame
stereo blocks (768 bytes of sample storage per candidate), while the existing
decoder continues. The paced owner tries the single publication slot once;
contention or an empty slot rejects without waiting or joining at the boundary.
It discards an unavailable candidate, does not retry at a later boundary, and
does not skip an old EOF, failed decoder, or unsafe send window. There is one
candidate at most, no media-descriptor duplication or new per-frame allocation,
and no helper, new wake source, or periodic work when there is no intent. The
implementation adds epoch metadata to the decode completion and a bounded
effective-anchor check; these are static bounds, not CPU or timing measurements.
On stop, fence admission closes before scoped join. An uninterruptible read
can still delay teardown, not keep the fence open.

At cutover, nonblocking authority and session acquisition, an exact old
full block, the checked clock window and the same physical fence precede the
no-fail mapping update. The old content checkpoint becomes ineligible for the
new content epoch; already admitted packets cannot be recalled. The graph
overlay belongs only to the exact already-visible direct plan and owner. It
does not accept a graph edit or advance its topology revision, and it is cleared
when the exact owner retires. The session generation
and control revision advance together and invalidate authorized detail watches;
the historical start receipt stays at its original revision. RTP sequence,
timestamp progression, SSRC, route and roster do not restart. Status still has
no presentation observation; sends do not justify one. This does not show
hardware alignment, native scheduling latency, or live receiver presentation.

### Private switch from sealed file to fixed HTTPS WAV

The same owner can instead consume one prospective URL switch decision. Both
sources are distinct, pre-registered catalog entries already in the same session
queue. A trusted caller supplies the one-shot URL policy for that exact session,
not a URL received over WSS. Fresh Control, the current revision and entry, and
both source and graph scopes must be valid before any fetch and again at
cutover. An active source that is not sealed is refused before any fetch. The
prospective authorization must cover the remaining resource lease. A shorter or
independently revocable playback grant is not supported; after cutover the
original resource lease and fence remain the sole live owner.

Fetch, parsing, preroll and cutover share one limit of 5 seconds from admission,
shortened by the caller's deadline, the controller's credential or the resource
lease. A boundary that the owner's minimum packet gap already places at or past
that limit is refused before any fetch. This is a lower bound, not a forecast:
the clock mapping has a bounded horizon and cannot vouch for a later boundary,
so an admitted switch can still expire. The old source then keeps playing.

The narrow importer uses one configured HTTPS origin with a pinned address,
explicit roots, no private headers, no query, no redirect and no retry. It
retains a complete fixed-length 48 kHz stereo PCM16 WAV of at most 4 MiB and at
most 20 seconds of audio after verified body completion. This is not a
kernel-sealed file, a generic proxy, or a new provider path. HTTP policy and
provenance stay in the engine. The existing file root and descriptor admission
rules remain in force for the old source.

One scoped helper runs the fetch, parser and two-block preroll; the old source
continues during open and stall. Pending cancellation wakes the helper and
competes with the exact cutover claim. It never closes an otherwise valid old
output. Resource retirement closes the existing fence, then cancels and joins
the helper and decoder. The paced path does not await I/O, retry, or free the
retained body. Cancellation or expiry before the boundary wakes the helper
to free a staged body and its slot at once. If the owner has already taken the
candidate, the helper waits for that poll to settle first. An installed body is
pinned through scoped teardown. The URL slot permits one retained payload of up
to 4 MiB process-wide, in addition to the existing Emby slot and sealed
descriptor extent, plus transport/parser storage, scoped thread/runtime overhead
and 768 bytes of preroll samples. These are static bounds, not a measurement of
total memory, CPU, latency or audible continuity. The helper's idle runtime and
its descriptors, but no rejected body, stay until teardown, after pacing ends.

The worker keeps its clock, cadence, RTP identity and exact physical fence.
Only a due full old block and a ready, authorized candidate in a valid send
window can install a new content epoch. A successful claim changes the active
queue entry, generation and revision together, without rewriting the queue
or the historical start receipt. No fallback follows a committed switch. This
slice permits one switch **or** one same-source sealed seek, not both; URL
seek, arbitrary source graphs, a public issuer, hardware alignment and
receiver presentation are not provided.

## Termination and isolation

The private endpoint owns the resource lifetime. Peer loss, malformed or unexpected handoff, resource expiry/revocation, explicit stop or shutdown, service-wide authority unsafety, graph/route loss, clock failure, missed send window, decoder failure, or transport failure closes the exact active fence before waiting for blocked work. Controller/grant revocation, binding replacement and request expiry retire eligible precommit work and block later receipt release; they do not undo resource-owned committed playback. No later queuing or stale completion may reactivate a closed fence. Monitor endpoint loss and expiry independently of a blocked collector/decode and of any request waiting for a reply. Reconcile the private terminal transaction and retire the matching registration before releasing resources; a stale task must not retire a successor. End-of-file drains only admitted, legal whole packets and records any omitted interval; EOF and kernel acceptance do not constitute presentation evidence. Stop closes ingress/egress, abandons remaining data and joins owned tasks before acknowledging shutdown. Endpoint loss and an uninterruptible kernel operation cannot be promised to join within a hard deadline; the existing supervisor must own containment/reaping, with fenced admission independent of join and no replay on restart. Already accepted kernel packets cannot be recalled. Other profiles and unrelated sessions retain their own lifetimes.

No provider progress or resume checkpoint is written without actual receiver evidence. Keep programme time, content epochs, physical presentation, resource and controller grants and clock qualification distinct. This single route is not a new general track interface, new mixer, or video runtime.

## Review and staging gates

This document is the first reviewable change: no source, build, release or behavior changes. Review the trust boundaries and agreement with the [Audio MVP gate](video-readiness.md#audio-mvp-review-gate). Time and frame units stay with the existing programme/audio path; graph validation, owner/roster isolation and handoff fencing remain mandatory. There is no new per-frame work, video dependency or measured cost claim in this proposal.

Subsequent implementation needs these dependencies, with no enabled profile until all applicable prerequisites are present. Work on the collector may proceed independently of the transport or authority producer:

1. A supervisor-owned opt-in activation, separately authenticated resource input contract and safe bounded supervisor-to-child transport, with exact launch profile/version tests, legacy supervisor and child rejection tests and descriptor cleanup tests. Synthetic test descriptors and local socketpairs suffice for transport and failure assertions; they do not prove authority or capability. Test wrong/missing/extra roles, truncated ancillary data, wrong version, partial/expired transfer, EOF/half-close, complete descriptor containment and cancellation with no retained alias or task. No borrowed file or arbitrary address from a LAN request.
2. An independently authorized resource-delegation producer and a separately reviewed scoped Control-grant issuance and delivery path for the actual playback caller. The foreground hosts `LocalService::issue_grant`; it can invoke it for Control only on a supervisor-authenticated instruction that carries an independently authorized issuer decision. The existing private `01` command remains Read-only. Test denial with just TLS, just browse permission, just resource delegation, just a LAN Control grant, expired/revoked authority, mismatched aliases and stale generations. Without these prerequisites there is no supported start. Ownership of the resource issuer, grant delivery and expiry policy must be reviewed before implementation; this proposal does not add them.
3. The Linux clock/route collector and exact egress timing qualification, including live device/route lease and fail-closed loss handling. Synthetic observations are valid for rejection and lifecycle tests only. No hardware, network or egress activation is authorized by this document. Separately authorized hardware qualification must measure uncertainty, scheduling error, link/device loss, and fail-closed behavior on the actual supported kernel/device; no capabilities-only fallback on kernels lacking the required data.
4. Wire the real supervisor composition into `LocalService` and the existing registered stream dispatch. Test the exact executable's start/inspect/stop lifecycle, resource revoke/expiry while decode/clock work is stalled, idempotent requests and terminal cleanup using synthetic authorized resources and scoped test-only inputs. Test that credential revocation prevents precommit publication and receipt replay without stopping an already committed output. Test no send before all qualifications and no later send after fence closure (excluding already admitted kernel work). Preserve the existing profile matrix and check v1 capability, command and receipt conformance before exposing live controls. Compare bounded work, wakeups, allocations, memory, packet timing and cleanup on constrained ARM64 as well as workstation targets.
5. Only a separately authorized independent receiver run can establish audible output. Verify timing, skew, recovery and actual presentation before claiming supported synchronized playback; the other [broadcast MVP](broadcast-mvp.md) directional gates remain open. No release or installation is implied.
